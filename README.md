# metal_shader_viewer

A Rust + Metal program that compiles Metal Shading Language source **at
runtime** and renders it in a native macOS window — a live viewer for
`.metal` files. No Xcode project, no prebuilt `.metallib`: the same compiler
backend that `xcrun metal` drives runs in-process via
`MTLCreateSystemDefaultDevice().newLibrary(source, ...)`.

## Run

macOS 13+ with the Xcode command line tools (`xcode-select --install`).
Zero third-party dependencies — only the `metal-cpp-rs` FFI crate.

```bash
cargo run --release                      # views ./triangle.metal
cargo run --release path/to/shader.metal # views any other file
```

The shipped `triangle.metal` is Apple's "Hello, Triangle!" sample: a
vertex-id-driven triangle with per-vertex red/green/blue colors.

## Controls

| Key          | Action                                              |
| ------------ | --------------------------------------------------- |
| `R`          | Recompile now (the file also auto-reloads on save)  |
| `1`          | Draw 3 vertices (triangle / fullscreen big triangle) |
| `2`          | Draw 6 vertices (two-triangle fullscreen quad)      |
| `S`          | Toggle the line-numbered source panel               |
| `UP` / `DOWN`| Scroll the source panel                             |
| `ESC`        | Quit                                                |

Live reload: save the file and the viewer recompiles on the next frame. If
the compiler rejects a change, the error text appears in a red panel over
the **last good frame** — fix the shader, save, and the render recovers
automatically. If the file does not exist yet, the viewer waits and loads
it the moment it appears.

## Shader conventions

* **Geometry from `[[vertex_id]]`** — the viewer binds no vertex buffers of
  its own (beyond the GUI's scratch), which is the style of Apple's
  "Hello, Triangle!" sample and of every shader in this gallery:

  ```metal
  vertex VertexOut my_vertex(uint vid [[vertex_id]]) {
      float2 positions[3] = { ... };
      ...
  }
  ```

  Pick `1` (3 vertices) or `2` (6 vertices, e.g. fullscreen quads) to match
  how many vertices your shader expects.

* **Function discovery** — the source is scanned for
  `vertex <ReturnType> name(...)` / `fragment <ReturnType> name(...)`
  declarations (comments and string literals stripped first) and the
  candidates are matched against the compiled library's function list.
  Fallback order: scanned names present in the library, then
  `vertex_main`/`fragment_main`, then `vertex*`/`*_vertex` shaped names.
  Any naming style works; the bound names are shown in the status line.

* **Uniforms (optional, gallery convention)** — if your fragment/vertex
  functions declare `constant float4* uniforms [[buffer(1)]]` (vertex
  stage) or `[[buffer(0)]]` (fragment stage), the viewer supplies the GUI
  chunk: `u[0] = (width, height, time_seconds, scale)` in canvas units,
  `u[1] = time`, `u[2] = delta time`. Animated shaders work out of the box.

* **No blending** — the viewer's pipeline disables blending, so what your
  fragment returns is exactly what you see.

* Runtime MSL compilation does not resolve `#include` directives (an
  Apple compiler limitation, same as any `newLibraryWithSource` caller) —
  keep each shader self-contained in one file.

## Project layout

```
metal_shader_viewer/
+-- Cargo.toml          depends only on metal-cpp-rs 0.1.0 (crates.io)
+-- triangle.metal      sample shader (the file this viewer was built for)
+-- src/
    +-- main.rs         the viewer: runtime compile, function discovery,
    |                   HUD panels, live reload, controls
    +-- gui/            shared AppKit/Metal window runtime (the same layer
        +-- mod.rs      the metal-cpp-rs gallery examples use: App/Frame,
        +-- appkit.rs   NSApplication + CAMetalLayer window, event loop,
        +-- font.rs     5x7 bitmap font, headless test harness
        +-- harness.rs
```

## Headless smoke test

The GUI runtime supports environment-driven testing (same harness as the
gallery examples) — render N frames, grab PNGs, exit 0:

```bash
METAL_GUI_FRAMES=30 METAL_GUI_SHOT_DIR=out METAL_GUI_SHOT_FRAMES=10,25 \
    cargo run --release
# -> out/metal_shader_viewer_f10.png, out/metal_shader_viewer_f25.png
```

Break the shader on purpose (e.g. delete a semicolon, save) and re-run:
the grabbed frames show the error panel over the last good triangle.

## Notes

* The HUD uses the gallery's 5x7 bitmap font, which maps lowercase letters
  to uppercase glyphs; shader output is of course unaffected.
* The window is layer-hosted `CAMetalLayer` with 4x MSAA; the user pipeline
  is built with a matching raster sample count.
* `metal_shader_viewer` is part of the same family as the `metal_todo_app`:
  both build on the zero-dependency Rust Metal bindings in `metal-cpp-rs`.
