//! Own the CUDA allocations and NVENC mappings of the encoder ring.

use std::ffi::c_void;
use std::ptr::null_mut;

use super::{Session, Submitted, status};
use crate::nvenc::ffi::{
    NV_ENC_BUFFER_FORMAT_ABGR, NV_ENC_INPUT_IMAGE, NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR, NV_ENC_MAP_INPUT_RESOURCE, NV_ENC_MAP_INPUT_RESOURCE_VER,
    NV_ENC_REGISTER_RESOURCE, NV_ENC_REGISTER_RESOURCE_VER, NV_ENC_SUCCESS,
};
use crate::nvenc::gpu::{Frame, Transfer};

pub(super) struct GpuSlot {
    address: u64,
    pitch: u32,
    registered: *mut c_void,
    mapped: *mut c_void,
    mapped_fmt: u32,
    copy_unsettled: bool,
}

pub(super) struct GpuAllocation {
    address: u64,
    unregistered: bool,
    copy_unsettled: bool,
}

impl Session {
    pub(in crate::nvenc) fn prepare_gpu(&mut self, slot: usize, frame: &Frame) -> Result<(), String> {
        if self.fmt != NV_ENC_BUFFER_FORMAT_ABGR || self.size != (frame.texture.width(), frame.texture.height()) {
            return Err("this NVENC session cannot accept the GPU frame format".into());
        }
        let mut transfer = match self.gpu_transfer.take() {
            Some(transfer) => transfer,
            None => Transfer::new(frame, self._device.uuid()?)?,
        };
        let address = self.gpu_slot(slot, &transfer)?;
        if let Err(error) = transfer.copy_to(frame, address) {
            if transfer.destination_unsettled()
                && let Some(input) = &mut self.slots[slot].gpu
            {
                input.copy_unsettled = true;
            }
            return Err(error);
        }
        self.gpu_transfer = Some(transfer);
        self.map_gpu(slot)
    }

    fn gpu_slot(&mut self, slot: usize, transfer: &Transfer) -> Result<u64, String> {
        if let Some(input) = &self.slots.get(slot).ok_or("no such NVENC buffer slot")?.gpu {
            if input.copy_unsettled {
                return Err("the previous CUDA copy into this NVENC slot did not settle".into());
            }
            if !input.mapped.is_null() || input.pitch != transfer.packed_pitch() {
                return Err("the NVENC GPU input slot is still mapped or its layout changed".into());
            }
            return Ok(input.address);
        }
        let register = self.api.list.nvEncRegisterResource.ok_or("no nvEncRegisterResource")?;
        self.api.list.nvEncUnregisterResource.ok_or("no nvEncUnregisterResource")?;
        let _current = self._device.push_current()?;
        let address = self._device.allocate(transfer.packed_bytes())?;
        // SAFETY: the CUDA context is current, the allocation belongs to it,
        // and it has the width, height and packed byte pitch in this descriptor.
        let (st, registered) = unsafe {
            let mut resource: NV_ENC_REGISTER_RESOURCE = std::mem::zeroed();
            resource.version = NV_ENC_REGISTER_RESOURCE_VER;
            resource.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
            resource.width = self.size.0;
            resource.height = self.size.1;
            resource.pitch = transfer.packed_pitch();
            resource.resourceToRegister = address as usize as *mut c_void;
            resource.bufferFormat = self.fmt;
            resource.bufferUsage = NV_ENC_INPUT_IMAGE;
            (register(self.enc, &mut resource), resource.registeredResource)
        };
        if st != NV_ENC_SUCCESS || registered.is_null() {
            // SAFETY: NVENC did not register the allocation.
            unsafe { self._device.free(address) };
            return Err(status("registering a CUDA input", st, self.enc, self.api));
        }
        self.slots[slot].gpu = Some(GpuSlot { address, pitch: transfer.packed_pitch(), registered, mapped: null_mut(), mapped_fmt: 0, copy_unsettled: false });
        Ok(address)
    }

    fn map_gpu(&mut self, slot: usize) -> Result<(), String> {
        let map = self.api.list.nvEncMapInputResource.ok_or("no nvEncMapInputResource")?;
        self.api.list.nvEncUnmapInputResource.ok_or("no nvEncUnmapInputResource")?;
        let input = self.slots.get_mut(slot).and_then(|s| s.gpu.as_mut()).ok_or("no such NVENC GPU slot")?;
        let current = self._device.push_current()?;
        // SAFETY: the input is registered with this encoder and the CUDA copy
        // is complete. NVENC has exclusive use of the mapping until unmap.
        let (st, mapped, mapped_fmt) = unsafe {
            let mut resource: NV_ENC_MAP_INPUT_RESOURCE = std::mem::zeroed();
            resource.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
            resource.registeredResource = input.registered;
            (map(self.enc, &mut resource), resource.mappedResource, resource.mappedBufferFmt)
        };
        if st != NV_ENC_SUCCESS || mapped.is_null() {
            return Err(status("mapping a CUDA input", st, self.enc, self.api));
        }
        input.mapped = mapped;
        input.mapped_fmt = mapped_fmt;
        drop(current);
        if mapped_fmt != self.fmt {
            self.unmap_gpu(slot)?;
            return Err(format!("NVENC mapped the CUDA input as {mapped_fmt:#x}, expected {:#x}", self.fmt));
        }
        Ok(())
    }

    pub(in crate::nvenc) fn submit_gpu(&mut self, slot: usize, pts: u64) -> Result<Submitted, String> {
        let s = self.slots.get(slot).ok_or("no such NVENC buffer slot")?;
        let input = s.gpu.as_ref().filter(|input| !input.mapped.is_null()).ok_or("no mapped NVENC input")?;
        self.submit_input(input.mapped, s.output, input.pitch, input.mapped_fmt, pts)
    }

    pub(super) fn unmap_gpu(&mut self, slot: usize) -> Result<(), String> {
        let Some(input) = self.slots.get_mut(slot).and_then(|s| s.gpu.as_mut()).filter(|input| !input.mapped.is_null()) else {
            return Ok(());
        };
        let unmap = self.api.list.nvEncUnmapInputResource.ok_or("no nvEncUnmapInputResource")?;
        let _current = self._device.push_current()?;
        // SAFETY: the slot owns this mapping. Its bitstream was read, or the
        // input was just mapped and was never submitted to the encoder.
        let st = unsafe { unmap(self.enc, input.mapped) };
        if st != NV_ENC_SUCCESS {
            return Err(status("unmapping a CUDA input", st, self.enc, self.api));
        }
        input.mapped = null_mut();
        Ok(())
    }

    pub(in crate::nvenc) fn gpu_slot_is_mapped(&self, slot: usize) -> bool {
        self.slots.get(slot).and_then(|s| s.gpu.as_ref()).is_some_and(|input| !input.mapped.is_null())
    }

    pub(in crate::nvenc) fn has_mapped_gpu_inputs(&self) -> bool {
        self.slots.iter().any(|slot| slot.gpu.as_ref().is_some_and(|input| !input.mapped.is_null()))
    }

    pub(super) fn unregister_gpu_inputs(&mut self) -> Vec<GpuAllocation> {
        if self.slots.iter().all(|slot| slot.gpu.is_none()) {
            return Vec::new();
        }
        let current = self._device.push_current().ok();
        self.slots
            .iter_mut()
            .filter_map(|s| s.gpu.take())
            .map(|input| {
                // SAFETY: NVENC owns each handle. A dropped encoder normally drained
                // all pictures before this. On driver error leave any still-owned
                // allocation alive until the session is destroyed.
                let unregistered = current.is_some()
                    && unsafe {
                        let unmapped = input.mapped.is_null()
                            || self.api.list.nvEncUnmapInputResource.is_some_and(|unmap| unmap(self.enc, input.mapped) == NV_ENC_SUCCESS);
                        unmapped && self.api.list.nvEncUnregisterResource.is_some_and(|unregister| unregister(self.enc, input.registered) == NV_ENC_SUCCESS)
                    };
                GpuAllocation { address: input.address, unregistered, copy_unsettled: input.copy_unsettled }
            })
            .collect()
    }

    pub(super) fn free_gpu_inputs(allocations: Vec<GpuAllocation>, destroyed: bool, mut free: impl FnMut(u64)) {
        for allocation in allocations {
            // NVENC cleanup cannot settle the CUDA copy. Leave its destination to
            // the driver when the last reference to the primary context is released.
            if !allocation.copy_unsettled && (allocation.unregistered || destroyed) {
                free(allocation.address);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GpuAllocation, Session};

    #[test]
    fn teardown_frees_settled_destinations_and_keeps_unsettled_ones() {
        let settled = 1;
        let unsettled = 2;
        for (unregistered, destroyed) in [(true, false), (false, true), (true, true)] {
            let allocations = vec![
                GpuAllocation { address: settled, unregistered, copy_unsettled: false },
                GpuAllocation { address: unsettled, unregistered, copy_unsettled: true },
            ];
            let mut freed = Vec::new();
            Session::free_gpu_inputs(allocations, destroyed, |address| freed.push(address));
            assert_eq!(freed, [settled]);
        }
    }
}
