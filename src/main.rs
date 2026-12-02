//! metal_shader_viewer — a live viewer for Metal shader code.
//!
//! Give it a `.metal` file and it compiles the source at runtime
//! (`MTLDevice::newLibrary` — the same compiler backend `xcrun metal`
//! drives) and renders the result in a native window. No Xcode project,
//! no prebuilt `.metallib`. Edit the file and the viewer recompiles on the
//! next frame; when the compiler rejects a change the message is shown on
//! a panel over the last good frame instead of killing the app.
//!
//!     cargo run --release                  # views ./triangle.metal
//!     cargo run --release path/to/shader.metal
//!
//! The vertex function is called with a plain vertex-id draw (3 or 6
//! vertices, switchable with `1` / `2`), matching the shader style Apple's
//! "Hello, Triangle!" sample and this gallery use: geometry comes from
//! `[[vertex_id]]`, not from a vertex buffer.
//!
//! Controls:
//!
//! * `R` — recompile now (the file is also watched and reloads itself)
//! * `1` — draw 3 vertices (triangle / fullscreen big-triangle shaders)
//! * `2` — draw 6 vertices (two-triangle fullscreen quads)
//! * `S` — toggle the line-numbered source panel
//! * `UP` / `DOWN` — scroll the source panel
//! * `ESC` — quit
//!
//! Function discovery: the source is scanned for
//! `vertex <ReturnType> name(...)` / `fragment <ReturnType> name(...)`
//! declarations (comments and strings stripped first) and the candidate
//! names are matched against the compiled library's function list. If the
//! scan comes up empty, conventional names decide (`vertex_main`,
//! `vertex`, `*_vertex`, ...). That is why `triangle_vertex` /
//! `triangle_fragment`, `vertex_main` / `fragment_main`, or any other
//! naming style just work.

mod gui;

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use metal_cpp_rs::prelude::*;

use gui::{Color, Vertex};

/// Must match the sample count of the GUI's multisampled render target
/// (`gui/mod.rs` renders every frame into a 4x MSAA attachment).
const SAMPLE_COUNT: u64 = 4;
/// Window size in points (`App::new_points`: the drawing canvas is exactly
/// this many drawing units).
const W: f64 = 900.0;
const H: f64 = 600.0;
/// Width of the source-code panel (clamped to half the window).
const SOURCE_PANEL_W: f32 = 420.0;
/// Bitmap text size in the source panel (height of one glyph pixel).
const CODE_SIZE: f32 = 1.5;
/// Bitmap text size in the error panel.
const ERROR_SIZE: f32 = 2.0;
/// Line advance of the 5x7 bitmap font: 7 glyph rows + 2 gap, in units of
/// the text size (mirrors `gui/font.rs`'s `LINE` constant).
const FONT_LINE: f32 = 9.0;

/// Pipeline for the HUD panels. Same vertex layout the GUI's stock shader
/// uses (`GuiVertex` + uniform chunk), drawn with alpha blending so the
/// panels can sit translucently over the user's shader. Panels are drawn
/// through `draw_custom` — after the user's shader, before the bitmap text
/// — which fixes the layering: shader, then panels, then text on top.
const PANEL_SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct GuiVertex {
    float2 pos;
    float4 color;
};

struct GuiOut {
    float4 position [[position]];
    float4 color;
};

vertex GuiOut vertex_main(const device GuiVertex* vertices [[buffer(0)]],
                          constant float4* uniforms [[buffer(1)]],
                          uint vid [[vertex_id]]) {
    float2 size = uniforms[0].xy;
    float2 ndc = float2(vertices[vid].pos.x / size.x * 2.0 - 1.0,
                        1.0 - vertices[vid].pos.y / size.y * 2.0);
    GuiOut out;
    out.position = float4(ndc, 0.0, 1.0);
    out.color = vertices[vid].color;
    return out;
}

fragment float4 fragment_main(GuiOut in [[stage_in]]) {
    return in.color;
}
"#;

fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if matches!(first.as_deref(), Some("-h" | "--help")) {
        eprintln!("usage: metal_shader_viewer [path/to/shader.metal]   (default: triangle.metal)");
        std::process::exit(0);
    }
    let path = first
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("triangle.metal"));

    autoreleasepool(|| {
        let app = gui::App::new_points("Metal Shader Viewer", W, H);
        let device: MTLDevice = **app.device();

        // The panel pipeline needs a `Strong` device handle; the default
        // device is process-global, so asking for it again hands back the
        // same GPU.
        let panel_device = unsafe { MTLCreateSystemDefaultDevice() };
        let panel_pso = gui::make_pipeline(&panel_device, PANEL_SHADER);

        let mut viewer = Viewer::new(path, panel_pso);
        viewer.gpu = unsafe { device.name().to_string() };
        viewer.reload(&device);
        app.run(move |f| viewer.frame(f, &device));
    });
}

// ---------------------------------------------------------------------------
// Viewer state.
// ---------------------------------------------------------------------------

/// What the viewer currently shows.
enum Status {
    /// The file is not readable (yet) — keep waiting for it to appear;
    /// the live reload picks it up as soon as it does.
    Waiting(String),
    /// Compiled fine; carries the function names actually bound.
    Ready { vertex: String, fragment: String },
    /// The last compile failed; carries the compiler's message. The last
    /// good pipeline (if any) stays on screen underneath.
    Failed(String),
}

struct Viewer {
    /// `.metal` file being watched.
    path: PathBuf,
    /// Last-seen modification time (the live-reload trigger).
    mtime: Option<SystemTime>,
    status: Status,
    /// Last successfully read source, split into lines for the code panel.
    source: Vec<String>,
    /// Render pipeline built from the source (`None` until the first
    /// successful compile).
    pso: Option<Strong<MTLRenderPipelineState>>,
    /// Pipeline the HUD panels are drawn with.
    panel_pso: Strong<MTLRenderPipelineState>,
    /// Vertices per draw call: 3 (triangle) or 6 (quad).
    vertex_count: usize,
    show_source: bool,
    /// First visible source line in the code panel.
    scroll: usize,
    /// GPU name, shown in the header.
    gpu: String,
    frames: u32,
    fps_tick: Instant,
    fps: u32,
}

impl Viewer {
    fn new(path: PathBuf, panel_pso: Strong<MTLRenderPipelineState>) -> Viewer {
        Viewer {
            path,
            mtime: None,
            status: Status::Waiting("loading...".to_string()),
            source: Vec::new(),
            pso: None,
            panel_pso,
            vertex_count: 3,
            show_source: true,
            scroll: 0,
            gpu: String::new(),
            frames: 0,
            fps_tick: Instant::now(),
            fps: 0,
        }
    }

    /// One frame: watch the file, read the keys, draw the shader, draw the
    /// HUD.
    fn frame(&mut self, f: &mut gui::Frame, device: &MTLDevice) {
        // Live reload: stat the file and recompile on any change.
        if mtime_of(&self.path) != self.mtime {
            self.reload(device);
        }

        if f.input.key_pressed(gui::key::R) {
            self.reload(device);
        }
        if f.input.key_pressed(gui::key::NUM_1) {
            self.vertex_count = 3;
        }
        if f.input.key_pressed(gui::key::NUM_2) {
            self.vertex_count = 6;
        }
        if f.input.key_pressed(gui::key::S) {
            self.show_source = !self.show_source;
        }
        if f.input.key_pressed(gui::key::UP) {
            self.scroll = self.scroll.saturating_sub(4);
        }
        if f.input.key_pressed(gui::key::DOWN) {
            self.scroll += 4;
        }

        // FPS, updated twice a second.
        self.frames += 1;
        let elapsed = self.fps_tick.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.fps = (self.frames as f32 / elapsed).round() as u32;
            self.frames = 0;
            self.fps_tick = Instant::now();
        }

        f.set_clear(Color::rgb(0.05, 0.05, 0.08));

        // The user's shader. The three (or six) dummy vertices are alpha 0,
        // so the GUI's default pass draws nothing for them; a
        // vertex-id-driven shader ignores the buffer entirely, and a shader
        // that does read the GUI vertex buffer receives a centered triangle
        // or quad. Uniform chunk: u[0] = (width, height, time, scale) from
        // the GUI, u[1] = time, u[2] = dt.
        if let Some(pso) = &self.pso {
            let verts = dummy_vertices(f.width, f.height, self.vertex_count);
            f.draw_custom(pso, &[f.time, f.dt], &verts);
        }

        self.draw_hud(f);
    }

    /// Re-read the file and rebuild the pipeline. A failed compile keeps
    /// the last good pipeline on screen and surfaces the message instead.
    fn reload(&mut self, device: &MTLDevice) {
        self.mtime = mtime_of(&self.path);
        let src = match std::fs::read_to_string(&self.path) {
            Ok(src) => src,
            Err(e) => {
                self.status = Status::Waiting(format!("{} - {}", self.path.display(), e));
                return;
            }
        };
        self.source = src
            .lines()
            .map(|l| l.replace('\t', "    "))
            .map(|l| l.chars().take(400).collect())
            .collect();
        match unsafe { compile_pipeline(device, &src) } {
            Ok((pso, vertex, fragment)) => {
                self.pso = Some(pso);
                self.status = Status::Ready { vertex, fragment };
                self.scroll = self.scroll.min(self.source.len().saturating_sub(1));
            }
            Err(msg) => {
                // Compiler dumps can be huge; keep the first 2000 chars.
                let short: String = msg.chars().take(2000).collect();
                self.status = Status::Failed(short);
            }
        }
    }

    fn draw_hud(&mut self, f: &mut gui::Frame) {
        let w = f.width;
        let h = f.height;

        // Header.
        f.text(16.0, 14.0, 4.0, "METAL SHADER VIEWER", Color::WHITE);
        let right = format!("{} FPS - {} VERTICES", self.fps, self.vertex_count);
        f.text(
            w - 16.0 - f.text_width(2.5, &right),
            20.0,
            2.5,
            &right,
            Color::GRAY,
        );
        let gpu = fit_text(f, 2.0, &format!("GPU: {}", self.gpu), w - 32.0);
        f.text(
            w - 16.0 - f.text_width(2.0, &gpu),
            40.0,
            2.0,
            &gpu,
            Color::GRAY,
        );

        // Source panel geometry (used by the header below it as the limit
        // for the left column).
        let pw = SOURCE_PANEL_W.min(w * 0.5);
        let px = w - pw - 16.0;
        let left_w = if self.show_source {
            px - 32.0
        } else {
            w - 32.0
        };

        let file = fit_text(f, 2.5, &format!("FILE: {}", self.path.display()), left_w);
        f.text(16.0, 44.0, 2.5, &file, Color::rgb(0.75, 0.78, 0.85));

        let (status, status_color) = match &self.status {
            Status::Ready { vertex, fragment } => (
                format!("READY - VERTEX {vertex}() - FRAGMENT {fragment}()"),
                Color::rgb(0.35, 0.95, 0.55),
            ),
            Status::Failed(_) if self.pso.is_some() => (
                "COMPILE FAILED - SHOWING LAST GOOD SHADER".to_string(),
                Color::ORANGE,
            ),
            Status::Failed(_) => ("COMPILE FAILED".to_string(), Color::rgb(1.0, 0.45, 0.45)),
            Status::Waiting(_) => ("WAITING FOR THE FILE...".to_string(), Color::YELLOW),
        };
        let status = fit_text(f, 2.5, &status, left_w);
        f.text(16.0, 62.0, 2.5, &status, status_color);

        // Error / waiting panel.
        let panel: Option<(Vec<String>, Color, Color, Color)> = match &self.status {
            Status::Failed(msg) => {
                let panel_w = if self.show_source {
                    px - 32.0
                } else {
                    w - 32.0
                };
                let mut lines = Vec::new();
                push_wrapped(f, ERROR_SIZE, panel_w - 24.0, msg, &mut lines);
                Some((
                    lines,
                    Color::rgba(0.12, 0.03, 0.05, 0.94),
                    Color::rgb(0.70, 0.25, 0.30),
                    Color::rgb(1.0, 0.60, 0.60),
                ))
            }
            Status::Waiting(msg) => {
                let panel_w = if self.show_source {
                    px - 32.0
                } else {
                    w - 32.0
                };
                let mut lines = Vec::new();
                push_wrapped(f, ERROR_SIZE, panel_w - 24.0, msg, &mut lines);
                Some((
                    lines,
                    Color::rgba(0.06, 0.08, 0.14, 0.94),
                    Color::rgb(0.30, 0.36, 0.55),
                    Color::rgb(0.75, 0.78, 0.88),
                ))
            }
            Status::Ready { .. } => None,
        };
        if let Some((lines, bg, border, text_color)) = panel {
            let panel_w = if self.show_source {
                px - 32.0
            } else {
                w - 32.0
            };
            let y = 84.0;
            let adv = FONT_LINE * ERROR_SIZE;
            let max_lines = (((h - 46.0 - y - 10.0) / adv) as usize).clamp(1, 16);
            let mut shown: Vec<String> = lines.iter().take(max_lines).cloned().collect();
            if lines.len() > max_lines {
                shown.push(format!(
                    "+{} MORE LINES - FIX THE SHADER AND SAVE TO RETRY",
                    lines.len() - max_lines
                ));
            }
            let ph = 10.0 + shown.len() as f32 * adv + 10.0;
            f.draw_custom(&self.panel_pso, &[], &quad_verts(16.0, y, panel_w, ph, bg));
            f.draw_custom(
                &self.panel_pso,
                &[],
                &frame_quad_verts(16.0, y, panel_w, ph, 1.0, border),
            );
            for (i, line) in shown.iter().enumerate() {
                f.text(
                    28.0,
                    y + 10.0 + i as f32 * adv,
                    ERROR_SIZE,
                    line,
                    text_color,
                );
            }
        }

        // Source panel.
        if self.show_source {
            let py = 64.0;
            let ph = h - py - 46.0;
            f.draw_custom(
                &self.panel_pso,
                &[],
                &quad_verts(px, py, pw, ph, Color::rgba(0.02, 0.04, 0.09, 0.92)),
            );
            f.draw_custom(
                &self.panel_pso,
                &[],
                &frame_quad_verts(px, py, pw, ph, 1.0, Color::rgb(0.30, 0.38, 0.62)),
            );
            let file_name = self
                .path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string());
            let title = fit_text(f, 2.0, &format!("SOURCE - {file_name}"), pw - 24.0);
            f.text(
                px + 12.0,
                py + 8.0,
                2.0,
                &title,
                Color::rgb(0.55, 0.62, 0.80),
            );

            if self.source.is_empty() {
                f.text(
                    px + 12.0,
                    py + 32.0,
                    CODE_SIZE,
                    "NO SOURCE LOADED YET.",
                    Color::GRAY,
                );
            } else {
                let adv = FONT_LINE * CODE_SIZE;
                let y0 = py + 30.0;
                let visible = (((ph - 44.0) / adv) as usize).max(1);
                let max_scroll = self.source.len().saturating_sub(visible);
                self.scroll = self.scroll.min(max_scroll);
                // 4-digit line number + 2 spaces, then the code column.
                let code_x = px + 12.0 + 54.0;
                let avail_w = (px + pw - 12.0 - code_x).max(24.0);
                for row in 0..visible {
                    let i = self.scroll + row;
                    let Some(line) = self.source.get(i) else {
                        break;
                    };
                    let y = y0 + row as f32 * adv;
                    let num = format!("{:>4}", i + 1);
                    f.text(px + 12.0, y, CODE_SIZE, &num, Color::rgb(0.38, 0.45, 0.62));
                    let mut s: String = line.chars().take(300).collect();
                    let over = f.text_width(CODE_SIZE, &s) > avail_w;
                    while !s.is_empty() && f.text_width(CODE_SIZE, &s) > avail_w {
                        s.pop();
                    }
                    if over && s.chars().count() >= 2 {
                        s.pop();
                        s.pop();
                        s.push('.');
                        s.push('.');
                    }
                    let color = if comment_line(line) {
                        Color::rgb(0.45, 0.55, 0.48)
                    } else {
                        Color::rgb(0.88, 0.90, 0.95)
                    };
                    f.text(code_x, y, CODE_SIZE, &s, color);
                }
                let lo = self.scroll + 1;
                let hi = (self.scroll + visible).min(self.source.len());
                let foot = format!("LINES {lo}-{hi} OF {} - UP/DOWN SCROLL", self.source.len());
                f.text(
                    px + 12.0,
                    py + ph - 20.0,
                    CODE_SIZE,
                    &foot,
                    Color::rgb(0.45, 0.52, 0.66),
                );
            }
        }

        // Help bar.
        f.text(
            16.0,
            h - 30.0,
            2.0,
            "R RELOAD - 1 TRIANGLE - 2 QUAD - S SOURCE PANEL - UP/DOWN SCROLL - ESC QUIT",
            Color::rgb(0.52, 0.56, 0.66),
        );
        f.text(
            16.0,
            h - 14.0,
            2.0,
            "AUTO-RELOADS ON SAVE - GEOMETRY FROM [[VERTEX_ID]] - ARG: SHADER.METAL",
            Color::rgb(0.40, 0.44, 0.54),
        );
    }
}

// ---------------------------------------------------------------------------
// Compilation.
// ---------------------------------------------------------------------------

/// Compile MSL source and build the viewer's render pipeline, returning the
/// pipeline plus the vertex/fragment function names it bound. Blending is
/// left off: what the fragment returns is exactly what you see.
///
/// # Safety
/// Calls into the Objective-C runtime.
unsafe fn compile_pipeline(
    device: &MTLDevice,
    src: &str,
) -> Result<(Strong<MTLRenderPipelineState>, String, String), String> {
    unsafe {
        let options = MTLCompileOptions::new();
        let source = NSString::from_str(src);
        let mut error = Strong::<NSError>::nil();
        let library = device.newLibrary(source.as_ref(), options.as_ref(), &mut error);
        if library.is_nil() {
            return Err(error_text(&error, "shader compile failed"));
        }

        let names = function_names(&library);
        let (vertex_scan, fragment_scan) = scan_functions(src);
        let none = || "<none>".to_string();
        let vertex_name = choose_function(&vertex_scan, &names, "vertex").ok_or_else(|| {
            format!(
                "no vertex function found in the compiled library.\n\
                 Declare one as `vertex <ReturnType> name(...)`.\n\
                 functions in library: {}",
                if names.is_empty() {
                    none()
                } else {
                    names.join(", ")
                }
            )
        })?;
        let fragment_name =
            choose_function(&fragment_scan, &names, "fragment").ok_or_else(|| {
                format!(
                    "no fragment function found in the compiled library.\n\
                 Declare one as `fragment <ReturnType> name(...)`.\n\
                 functions in library: {}",
                    if names.is_empty() {
                        none()
                    } else {
                        names.join(", ")
                    }
                )
            })?;

        let vertex_fn = library.newFunction(NSString::from_str(&vertex_name).as_ref());
        let fragment_fn = library.newFunction(NSString::from_str(&fragment_name).as_ref());
        if vertex_fn.is_nil() || fragment_fn.is_nil() {
            return Err(format!(
                "function lookup failed for {vertex_name} / {fragment_name}"
            ));
        }

        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(vertex_fn.as_ref());
        desc.setFragmentFunction(fragment_fn.as_ref());
        // Must match the sample count of the MSAA attachment the GUI
        // renders into.
        desc.setRasterSampleCount(SAMPLE_COUNT);
        let color0 = desc.colorAttachments().objectAtIndexedSubscript(0);
        color0.setPixelFormat(MTLPixelFormat::PixelFormatBGRA8Unorm);

        let mut error = Strong::<NSError>::nil();
        let pso = device.newRenderPipelineState(desc.as_ref(), &mut error);
        if pso.is_nil() {
            return Err(error_text(&error, "pipeline creation failed"));
        }
        Ok((pso, vertex_name, fragment_name))
    }
}

/// The compiler's message for a failed call (`<no error object>` when the
/// error out-parameter stayed nil).
///
/// # Safety
/// Calls into the Objective-C runtime.
unsafe fn error_text(error: &Strong<NSError>, what: &str) -> String {
    unsafe {
        let detail = if error.is_nil() {
            "<no error object>".to_string()
        } else {
            error.localizedDescription().to_string()
        };
        format!("{what}: {detail}")
    }
}

/// Collect the compiled library's function names.
///
/// # Safety
/// Calls into the Objective-C runtime.
unsafe fn function_names(library: &MTLLibrary) -> Vec<String> {
    unsafe {
        let list = library.functionNames();
        (0..list.count())
            .map(|i| list.objectAtIndex(i).to_string())
            .collect()
    }
}

/// Scan MSL source for `vertex` / `fragment` function declarations and
/// return the candidate function names in source order as
/// (vertex, fragment) lists. Comments and string literals are stripped
/// first so a comment that merely mentions "vertex" cannot confuse the
/// scan, and a candidate only counts when the name is directly followed by
/// `(` — the qualifier, the return type, then the name.
fn scan_functions(src: &str) -> (Vec<String>, Vec<String>) {
    let stripped = strip_comments_and_strings(src);
    let b = stripped.as_bytes();

    // Identifier tokens with their end offsets.
    let mut toks: Vec<(&str, usize)> = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'_' || b[i].is_ascii_alphabetic() {
            let start = i;
            while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
                i += 1;
            }
            toks.push((&stripped[start..i], i));
        } else {
            i += 1;
        }
    }

    let (mut vertex, mut fragment) = (Vec::new(), Vec::new());
    for k in 0..toks.len() {
        let stage = toks[k].0;
        if (stage != "vertex" && stage != "fragment") || k + 2 >= toks.len() {
            continue;
        }
        let (name, end) = toks[k + 2];
        let followed_by_paren = b[end..]
            .iter()
            .find(|&&c| !c.is_ascii_whitespace())
            .is_some_and(|&c| c == b'(');
        if !followed_by_paren {
            continue;
        }
        if stage == "vertex" {
            vertex.push(name.to_string());
        } else {
            fragment.push(name.to_string());
        }
    }
    (vertex, fragment)
}

/// Remove `// ...`, `/* ... */`, `"..."` and `'...'` regions so the
/// function scan only sees real code (newlines are kept).
fn strip_comments_and_strings(src: &str) -> String {
    enum S {
        Code,
        LineComment,
        BlockComment,
        Str,
        Char,
    }
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut s = S::Code;
    while let Some(c) = chars.next() {
        match s {
            S::Code => match c {
                '/' => match chars.peek() {
                    Some('/') => {
                        chars.next();
                        s = S::LineComment;
                    }
                    Some('*') => {
                        chars.next();
                        s = S::BlockComment;
                    }
                    _ => out.push('/'),
                },
                '"' => {
                    s = S::Str;
                    out.push(' ');
                }
                '\'' => {
                    s = S::Char;
                    out.push(' ');
                }
                _ => out.push(c),
            },
            S::LineComment => {
                if c == '\n' {
                    s = S::Code;
                    out.push('\n');
                }
            }
            S::BlockComment => {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    s = S::Code;
                } else if c == '\n' {
                    out.push('\n');
                }
            }
            S::Str => {
                if c == '\\' {
                    chars.next();
                } else if c == '"' {
                    s = S::Code;
                }
            }
            S::Char => {
                if c == '\\' {
                    chars.next();
                } else if c == '\'' {
                    s = S::Code;
                }
            }
        }
    }
    out
}

/// Pick which compiled function to bind for a stage. Scan candidates that
/// really exist in the library win (source order decides ties), then
/// conventional names, then anything mentioning the stage keyword.
fn choose_function(scan: &[String], names: &[String], stage: &str) -> Option<String> {
    for cand in scan {
        if names.iter().any(|n| n == cand) {
            return Some(cand.clone());
        }
    }
    let main = format!("{stage}_main");
    let prefix = format!("{stage}_");
    let suffix = format!("_{stage}");
    let mut best: Option<(i32, &String)> = None;
    for n in names {
        let score = if *n == main || *n == stage {
            3
        } else if n.starts_with(&prefix) || n.ends_with(&suffix) {
            2
        } else if n.contains(stage) {
            1
        } else {
            0
        };
        if score > 0 && best.is_none_or(|(s, _)| score > s) {
            best = Some((score, n));
        }
    }
    best.map(|(_, n)| n.clone())
}

// ---------------------------------------------------------------------------
// Drawing helpers.
// ---------------------------------------------------------------------------

/// Geometry for the draw call — invisible in the GUI's default pass
/// (alpha 0), ignored by vertex-id-driven shaders, and a sensible centered
/// shape for a shader that does read the GUI vertex buffer.
fn dummy_vertices(w: f32, h: f32, count: usize) -> Vec<Vertex> {
    let c = Color::rgba(1.0, 1.0, 1.0, 0.0);
    if count >= 6 {
        let (x0, y0) = (w * 0.25, h * 0.25);
        let (x1, y1) = (w * 0.75, h * 0.75);
        return vec![
            Vertex::new(x0, y0, c),
            Vertex::new(x1, y0, c),
            Vertex::new(x0, y1, c),
            Vertex::new(x1, y0, c),
            Vertex::new(x1, y1, c),
            Vertex::new(x0, y1, c),
        ];
    }
    vec![
        Vertex::new(w * 0.5, h * 0.20, c),
        Vertex::new(w * 0.30, h * 0.74, c),
        Vertex::new(w * 0.70, h * 0.74, c),
    ]
}

/// One filled rectangle as two triangles.
fn quad_verts(x: f32, y: f32, w: f32, h: f32, c: Color) -> Vec<Vertex> {
    let (x1, y1) = (x + w, y + h);
    vec![
        Vertex::new(x, y, c),
        Vertex::new(x1, y, c),
        Vertex::new(x, y1, c),
        Vertex::new(x1, y, c),
        Vertex::new(x1, y1, c),
        Vertex::new(x, y1, c),
    ]
}

/// Rectangle outline, `border` thick, as four filled rectangles.
fn frame_quad_verts(x: f32, y: f32, w: f32, h: f32, border: f32, c: Color) -> Vec<Vertex> {
    let mut v = Vec::with_capacity(24);
    v.extend(quad_verts(x, y, w, border, c));
    v.extend(quad_verts(x, y + h - border, w, border, c));
    v.extend(quad_verts(x, y + border, border, h - 2.0 * border, c));
    v.extend(quad_verts(
        x + w - border,
        y + border,
        border,
        h - 2.0 * border,
        c,
    ));
    v
}

/// Greedy word wrap for panel text; tokens wider than the whole line are
/// hard-split at the character that overflows.
fn push_wrapped(f: &gui::Frame, size: f32, max_w: f32, text: &str, out: &mut Vec<String>) {
    for raw in text.lines() {
        let mut cur = String::new();
        for word in raw.split(' ') {
            if f.text_width(size, word) > max_w {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                for ch in word.chars() {
                    let mut test = cur.clone();
                    test.push(ch);
                    if !cur.is_empty() && f.text_width(size, &test) > max_w {
                        out.push(std::mem::take(&mut cur));
                    }
                    cur.push(ch);
                }
                continue;
            }
            let cand = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if f.text_width(size, &cand) <= max_w {
                cur = cand;
            } else {
                out.push(std::mem::take(&mut cur));
                cur = word.to_string();
            }
        }
        out.push(cur);
    }
}

/// Truncate a single line to `max_w`, ending it with `..` when cut.
fn fit_text(f: &gui::Frame, size: f32, s: &str, max_w: f32) -> String {
    if f.text_width(size, s) <= max_w {
        return s.to_string();
    }
    let mut t: String = s.chars().take(256).collect();
    while !t.is_empty() && f.text_width(size, &t) > max_w {
        t.pop();
    }
    if t.chars().count() >= 2 {
        t.pop();
        t.pop();
        t.push('.');
        t.push('.');
    }
    t
}

/// Is this source line a comment (dimmed in the code panel)?
fn comment_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with("/*") || t.starts_with("*")
}

/// Last modification time of `path`, if it exists.
fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
