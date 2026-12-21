# Patched dependencies

Copies of crates.io crates with a fix Spacebooster needs, wired in through `[patch.crates-io]`
in the root `Cargo.toml`. Each one is the published crate with a small change, marked
"Spacebooster's patch" in the code. Drop a copy once a release upstream has the fix.

## femtovg 0.27.0

Slint's GPU renderer (femtovg on wgpu) rebuilt its render pipelines, compiling their shaders,
on almost every frame. It keeps a pipeline cache, but after each flush it dropped every pipeline
that flush hadn't used, and a Slint frame is several flushes (cached layers into textures, then
the window), so each flush threw away the others' pipelines.

The change, in `src/renderer/wgpu.rs`: a pipeline is dropped only after it has gone unused for
600 flushes in a row (`PIPELINE_IDLE_FLUSHES`).

Measured on an M1 MacBook Pro, Settings page redrawing continuously: a frame took 7–8 ms to draw,
three quarters of it in `create_render_pipeline`; with the patch, 2–4 ms. That is the difference
between missing and making a 120 Hz frame (8.3 ms).
