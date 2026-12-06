# ONNX Runtime runtime library

The ONNX Runtime dynamic library is **not bundled** with the application. The
optional local privacy model (AstrLink Guard) downloads the official Microsoft
PyPI wheel on first use, extracts the platform-specific library into
`<privacy_models_dir>/runtime/`, and records the pinned wheel SHA-256 in a
sibling `<library>.sha256` marker. A managed copy is only accepted when the
marker still matches the pinned digest.

Resolution order used by `privacy/onnx_runtime.rs`:

1. `AI_TOOLBOX_ONNXRUNTIME_PATH`, when it points at an existing file. This is
   the manual escape hatch for unsupported platforms and offline setups.
2. The managed copy under `<privacy_models_dir>/runtime/<library>` when its
   marker matches.

If neither is available the local model reports `runtime_missing` and, when the
model is enabled for live traffic, requests fail closed with
`privacy_model_failed: unavailable` until the runtime is downloaded or the user
disables the model. Rule-based masking is unaffected.

## Pinned wheels

All wheels come from PyPI package `onnxruntime==1.31.0` (cp312 builds) and are
verified by exact archive size and SHA-256 before extraction:

| Platform | Wheel | Archive bytes | SHA-256 |
| --- | --- | ---: | --- |
| Windows x86_64 | `onnxruntime-1.31.0-cp312-cp312-win_amd64.whl` | 14,888,841 | `09d56445c1753e66e0912de69d3f0184016ad9a191dcd6925bf5dd570d2bfbe5` |
| Windows aarch64 | `onnxruntime-1.31.0-cp312-cp312-win_arm64.whl` | 14,740,604 | `5c54a0eb7b2b4eef3eb9dcfaf82f5ce880db07288dc309574f6657e9da5cc754` |
| macOS aarch64 | `onnxruntime-1.31.0-cp312-cp312-macosx_14_0_arm64.whl` | 20,882,054 | `aaab9b3af536b06ca27ab5e35e3d429c97457ce76cf298af103f687e8b9975c0` |
| Linux x86_64 | `onnxruntime-1.31.0-cp312-cp312-manylinux_2_28_x86_64.whl` | 23,760,984 | `5e129d6c56abd53e659cb70f00a108d6824086470ff99c2e47a82e5786563db3` |
| Linux aarch64 | `onnxruntime-1.31.0-cp312-cp312-manylinux_2_28_aarch64.whl` | 21,420,804 | `35758d7606d578ec5b9d65f6e8a1f488013194c3f6097038a3223cb26d35ef9a` |

Extracted targets:

- Windows: `onnxruntime/capi/onnxruntime.dll` → `onnxruntime.dll`
- macOS: `onnxruntime/capi/libonnxruntime.1.31.0.dylib` → `libonnxruntime.dylib`
- Linux: `onnxruntime/capi/libonnxruntime.so.1.31.0` → `libonnxruntime.so`

Other platforms have no managed download. They can still point
`AI_TOOLBOX_ONNXRUNTIME_PATH` at a compatible library.

## License

MIT — see `tauri/licenses/MIT-ONNX-Runtime.txt`.

## Why dynamic loading

Do not replace it with a static library: `ort` 2.0.0-rc.15's prebuilt static
ONNX Runtime requires a newer MSVC STL than the project's Windows toolchain
links, so the runtime must be loaded dynamically. The application calls
`ort::init_from` with the resolved absolute path; calling `ort::init()` can pick
up an incompatible `onnxruntime.dll` from `PATH`.
