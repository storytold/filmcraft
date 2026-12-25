//! Split the NV12 planes on the video device. Keep the decoded samples in
//! their original range, with one UV pair for each 2x2 block of luma.
use super::{CopyFence, Gpu, submit_copy};
use windows::Win32::Graphics::{
    Direct3D::{D3D_SRV_DIMENSION_TEXTURE2D, Fxc::D3DCompile},
    Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
        D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11ComputeShader,
        ID3D11Device, ID3D11Texture2D,
    },
    Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC},
};
use windows::core::{Error, Result, s};

const SPLIT: &[u8] = br"
Texture2D<float> yIn : register(t0);
Texture2D<float2> uvIn : register(t1);
RWTexture2D<unorm float> yOut : register(u0);
RWTexture2D<unorm float2> uvOut : register(u1);
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint w, h;
    uvOut.GetDimensions(w,h);
    if (id.x >= w || id.y >= h) return;
    uvOut[id.xy] = uvIn.Load(int3(id.xy,0));
    [unroll] for (uint j=0;j<2;j++)
      [unroll] for (uint i=0;i<2;i++){
          uint2 p=id.xy*2+uint2(i,j);
          yOut[p]=yIn.Load(int3(p,0));
      }
}";

fn compile(device: &ID3D11Device) -> Result<ID3D11ComputeShader> {
    let mut shader = None;
    let mut code = None;
    // SAFETY: immutable in-process source without includes. The blob lives
    // through CreateComputeShader and the compiler owns the reported byte range.
    unsafe {
        D3DCompile(SPLIT.as_ptr().cast(), SPLIT.len(), None, None, None, s!("main"), s!("cs_5_0"), 0, 0, &mut code, None)?;
        let blob = code.ok_or_else(Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateComputeShader(bytes, None, Some(&mut shader))?;
    }
    shader.ok_or_else(Error::empty)
}

pub(super) fn split(gpu: &Gpu, src: &ID3D11Texture2D, index: u32, area: &D3D11_BOX, sample_cached: bool) -> Result<([ID3D11Texture2D; 2], CopyFence, bool)> {
    let w = area.right - area.left;
    let h = area.bottom - area.top;
    let device = &gpu.device;
    let shader = gpu.split_shader.get_or_init(|| compile(device)).as_ref().map_err(Clone::clone)?;
    let make = |width, height, format, shared| {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: if shared { (D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32 } else { D3D11_BIND_SHADER_RESOURCE.0 as u32 },
            MiscFlags: if shared { (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED.0) as u32 } else { 0 },
            ..Default::default()
        };
        let mut dst = None;
        // SAFETY: dimensions follow the checked even crop. No CPU data is supplied.
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut dst))?;
        }
        dst.ok_or_else(Error::empty)
    };
    // Bound the dispatch by the visible output. The private decoder copy
    // can include aligned rows below it (e.g. 1088 rows for a 1080p picture).
    let views_for = |input: &ID3D11Texture2D| -> Result<_> {
        let mut views = [None, None];
        for (i, format) in [DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM].into_iter().enumerate() {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
            };
            // SAFETY: single-mip, non-array NV12 texture with shader binding.
            unsafe { device.CreateShaderResourceView(input, Some(&desc), Some(&mut views[i]))? };
        }
        Ok(views)
    };
    let direct = sample_cached && index == 0 && area.left == 0 && area.top == 0;
    let (copy, views) = match direct.then(|| views_for(src).ok()).flatten() {
        Some(views) => (None, views),
        None => {
            let input = make(w, h, DXGI_FORMAT_NV12, false)?;
            let views = views_for(&input)?;
            (Some(input), views)
        }
    };
    let planes = [make(w, h, DXGI_FORMAT_R8_UNORM, true)?, make(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM, true)?];
    let mut outputs = [None, None];
    let mut deferred = None;
    let mut list = None;
    // SAFETY: each typed view selects one NV12 plane. The two outputs have
    // matching extents. A private deferred context isolates decoder state.
    unsafe {
        for (plane, output) in planes.iter().zip(&mut outputs) {
            device.CreateUnorderedAccessView(plane, None, Some(output))?;
        }
        device.CreateDeferredContext(0, Some(&mut deferred))?;
        let ctx = deferred.ok_or_else(Error::empty)?;
        ctx.CSSetShader(shader, None);
        ctx.CSSetShaderResources(0, Some(&views));
        ctx.CSSetUnorderedAccessViews(0, 2, Some(outputs.as_ptr()), None);
        ctx.Dispatch((w / 2).div_ceil(8), (h / 2).div_ceil(8), 1);
        ctx.FinishCommandList(false, Some(&mut list))?;
    }
    let list = list.ok_or_else(Error::empty)?;
    let fence = submit_copy(gpu, src, index, area, copy.as_ref(), Some(&list))?;
    Ok((planes, fence, copy.is_none()))
}
