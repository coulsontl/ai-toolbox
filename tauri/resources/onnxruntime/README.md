# ONNX Runtime runtime library

`onnxruntime.dll` is the official Windows x64 ONNX Runtime 1.31.0 runtime used
by the optional local privacy model (AstrLink Guard). It is embedded into the
application binary at compile time and written to the privacy model directory
on first use, because `ort`'s `load-dynamic` mode needs a filesystem path.

- Source archive: <https://github.com/microsoft/onnxruntime/releases/tag/v1.31.0>
  (`onnxruntime-win-x64-1.31.0.zip`)
- Archive SHA-256: `3958d8a44984160692c1b4ffd0de3cb48f8c39f9d34bb31e433db06e30b82195`
- Extracted file: `onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll`
- File size: 17,253,176 bytes
- File SHA-256: `0c42dc4e278f0968fdf9ebf1b1e54a74c657a9942e70803e453c91993451cf4c`
- License: MIT (see `tauri/licenses/MIT-ONNX-Runtime.txt`)

Do not replace it with a static library: `ort` 2.0.0-rc.15's prebuilt static
ONNX Runtime requires a newer MSVC STL than the project's Windows toolchain
links, so the runtime must be loaded dynamically. The application must call
`ort::init_from` with this file's copied path; calling `ort::init()` can pick
up an incompatible `onnxruntime.dll` from `PATH`.

macOS and Linux runtime libraries are not bundled yet. On those platforms the
local model reports "runtime unavailable" and rule-based masking continues.
