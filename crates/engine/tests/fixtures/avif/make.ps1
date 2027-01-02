# Original synthetic 16x16 colour and transparency fixtures for the native sequence test.
# Run with PowerShell and an FFmpeg build containing libaom-av1. No input media needed.
param([string] $FFmpeg = 'ffmpeg')
$ErrorActionPreference = 'Stop'
foreach ($frame in @(@('red',64,1), @('blue',192,2))) {
    $colour, $alpha, $number = $frame
    $path = Join-Path $PSScriptRoot ("render_{0:D4}.avif" -f $number)
    & $FFmpeg -v error -y -f lavfi -i "color=$colour`:s=16x16,format=yuv444p" `
        -f lavfi -i "nullsrc=s=16x16,format=gray,geq=lum=$alpha" `
        -map 0:v -map 1:v -frames:v:0 1 -frames:v:1 1 -c:v libaom-av1 -still-picture 1 `
        -threads 1 -cpu-used 6 -crf 0 -color_range:v:1 pc -map_metadata -1 $path
    if ($LASTEXITCODE) { throw "Could not generate $path" }
}
