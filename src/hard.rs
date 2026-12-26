//! [`Renderer`] with OpenGL: ES 3.0 on Android and Linux, 3.3 on Windows.
//!
//! The video memory is there twice. `fine` is what is drawn into: every pixel
//! of the console is `scale` by `scale` dots, with a colour of 8 bits a part
//! and the mask bit in a second picture. `plain` has the console's own 16 bits
//! (low byte in red, high byte in green), and textures and palettes are read
//! from it. Drawing makes `plain` and the processor's copy fall behind. That is
//! noted in tiles of 16 by 16 pixels, and put right when someone looks there.
//!
//! The mask bit is also in the depth picture, so that the chip itself leaves
//! masked pixels alone: they have depth 0, and all others the depth of what
//! drew them, which goes down with everything drawn.

use glow::{Context as Gl, HasContext, PixelPackData, PixelUnpackData};

use crate::accel::{Ink, Rect, Renderer, View};
use crate::gpu::Frame;
use crate::glcontext::Context;
use crate::raster::{VRAM_H, VRAM_W, Vertex, Vram};

const TILE: usize = 16;

/// A mark for each tile of the memory.
#[derive(Default)]
struct Tiles([u64; VRAM_H / TILE]);

impl Tiles {
    /// The rows and columns that `r`, which goes over no edge, touches.
    fn rows(r: Rect) -> (std::ops::Range<usize>, u64) {
        let (x0, x1) = (r.x / TILE, (r.x + r.w).div_ceil(TILE));
        (r.y / TILE..(r.y + r.h).div_ceil(TILE), u64::MAX >> (64 - (x1 - x0)) << x0)
    }

    fn mark(&mut self, r: Rect) {
        let (rows, bits) = Self::rows(r);
        self.0[rows].iter_mut().for_each(|row| *row |= bits);
    }

    fn any(&self, r: Rect) -> bool {
        let (rows, bits) = Self::rows(r);
        self.0[rows].iter().any(|row| row & bits != 0)
    }

    /// Take the marks in `r` away, and return them as runs of tiles.
    fn take(&mut self, r: Rect) -> Vec<Rect> {
        let (rows, bits) = Self::rows(r);
        let mut runs = Vec::new();
        for y in rows {
            let mut set = self.0[y] & bits;
            self.0[y] &= !bits;
            while set != 0 {
                let x = set.trailing_zeros() as usize;
                let n = (set >> x).trailing_ones() as usize;
                set &= !(u64::MAX >> (64 - n) << x);
                runs.push(Rect { x: x * TILE, y: y * TILE, w: n * TILE, h: TILE });
            }
        }
        runs
    }

    /// Take the marks of tiles that are wholly in `r` away.
    fn clear_inside(&mut self, r: Rect) {
        let (x0, x1) = (r.x.div_ceil(TILE), (r.x + r.w) / TILE);
        let (y0, y1) = (r.y.div_ceil(TILE), (r.y + r.h) / TILE);
        if x0 < x1 && y0 < y1 {
            self.take(Rect { x: x0 * TILE, y: y0 * TILE, w: (x1 - x0) * TILE, h: (y1 - y0) * TILE });
        }
    }
}

/// A corner, as the graphics chip gets it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Corner {
    x: f32,
    y: f32,
    depth: f32,
    u: f32,
    v: f32,
    colour: [f32; 3],
    /// How to draw and the texture page, the palette, the window, the limits.
    info: [u32; 4],
}

/// In the first word of [`Corner::info`].
const RAW: u32 = 4;
const SEMI: u32 = 8;
const SET_MASK: u32 = 16;
/// The texture's limits do not count.
const FREE: u32 = 128;

/// What a batch has in common.
#[derive(Clone, Copy, PartialEq)]
struct Kind {
    min: (i32, i32),
    max: (i32, i32),
    check_mask: bool,
    /// Half-transparent by taking away, which is another setting of the chip.
    takes: bool,
    textured: bool,
}

const DRAW_VERTEX: &str = "
layout(location = 0) in vec3 at;
layout(location = 1) in vec2 texel;
layout(location = 2) in vec3 colour;
layout(location = 3) in uvec4 info;
out vec2 v_texel;
out vec3 v_colour;
flat out float v_depth;
flat out uvec4 v_info;
void main() {
    gl_Position = vec4(at.x / 512.0 - 1.0, at.y / 256.0 - 1.0, 0.0, 1.0);
    v_texel = texel;
    v_colour = colour;
    v_depth = at.z;
    v_info = info;
}";

/// Reads `plain` as the console's 16 bits.
const READ: &str = "
uniform sampler2D plain;
uint read(int x, int y) {
    vec2 t = texelFetch(plain, ivec2(x & 1023, y & 511), 0).rg;
    return uint(t.r * 255.0 + 0.5) | uint(t.g * 255.0 + 0.5) << 8;
}
vec3 parts(uint p) {
    return vec3(float(p & 31u), float(p >> 5 & 31u), float(p >> 10 & 31u)) / 31.0;
}";

/// The alpha of `out_colour` is how much of what was there stays.
const DRAW: &str = "
in vec2 v_texel;
in vec3 v_colour;
flat in float v_depth;
flat in uvec4 v_info;
layout(location = 0) out vec4 out_colour;
layout(location = 1) out vec4 out_mask;
// 0: all. 1: only what is not transparent. 2: only what is.
uniform int only;
void main() {
    uint how = v_info.x;
    uint depth = how & 3u;
    vec3 light = clamp(v_colour, 0.0, 255.0);
    vec3 colour = light / 255.0;
    bool top = false;
    if (depth != 3u) {
        ivec2 t = ivec2(floor(v_texel));
        if ((how & 128u) == 0u) {
            uint l = v_info.w;
            t = clamp(t, ivec2(l & 255u, l >> 8 & 255u), ivec2(l >> 16 & 255u, l >> 24));
        }
        uint w = v_info.z;
        t = t & 255 & ivec2(w & 255u, w >> 8 & 255u) | ivec2(w >> 16 & 255u, w >> 24);
        int x = int(how >> 8 & 15u) * 64;
        int y = int(how >> 12 & 1u) * 256 + t.y;
        ivec2 clut = ivec2(v_info.y & 1023u, v_info.y >> 16);
        uint p;
        if (depth == 0u) {
            p = read(x + (t.x >> 2), y) >> uint((t.x & 3) * 4) & 15u;
            p = read(clut.x + int(p), clut.y);
        } else if (depth == 1u) {
            p = read(x + (t.x >> 1), y) >> uint((t.x & 1) * 8) & 255u;
            p = read(clut.x + int(p), clut.y);
        } else {
            p = read(x + t.x, y);
        }
        if (p == 0u) discard;
        top = p >> 15 != 0u;
        colour = parts(p);
        if ((how & 4u) == 0u) colour = min(colour * light / 128.0, 1.0);
    }
    bool semi = (how & 8u) != 0u && (depth == 3u || top);
    if (only == 1 && semi || only == 2 && !semi) discard;
    float stays = 0.0;
    if (semi) {
        uint blend = how >> 5 & 3u;
        stays = blend == 0u ? 0.5 : 1.0;
        colour *= blend == 0u ? 0.5 : blend == 3u ? 0.25 : 1.0;
    }
    bool mask = top || (how & 16u) != 0u;
    out_colour = vec4(colour, stays);
    out_mask = vec4(0.0, 0.0, 0.0, mask ? 1.0 : 0.0);
    gl_FragDepth = mask ? 0.0 : v_depth;
}";

/// A plain rectangle: `at` goes over the picture from -1 to 1.
const BOX_VERTEX: &str = "
layout(location = 0) in vec2 at;
void main() { gl_Position = vec4(at, 0.0, 1.0); }";

/// From `plain` to `fine`.
const PAINT: &str = "
layout(location = 0) out vec4 out_colour;
layout(location = 1) out vec4 out_mask;
uniform int scale;
uniform float depth;
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy) / scale;
    uint p = read(at.x, at.y);
    bool mask = p >> 15 != 0u;
    out_colour = vec4(parts(p), 0.0);
    out_mask = vec4(0.0, 0.0, 0.0, mask ? 1.0 : 0.0);
    gl_FragDepth = mask ? 0.0 : depth;
}";

/// From `fine` to `plain`: the dot in the middle of each pixel. A mixture of
/// its dots would be a wrong number where the memory holds no picture.
const PACK: &str = "
out vec4 out_colour;
uniform sampler2D fine;
uniform sampler2D mask;
uniform int scale;
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy) * scale + scale / 2;
    uvec3 c = uvec3(texelFetch(fine, at, 0).rgb * 255.0 + 0.5) >> 3;
    uint p = c.r | c.g << 5 | c.b << 10;
    if (texelFetch(mask, at, 0).a > 0.5) p |= 0x8000u;
    out_colour = vec4(float(p & 255u) / 255.0, float(p >> 8) / 255.0, 0.0, 1.0);
}";

/// From a copy of a part of `fine` back to it, at another place.
const STAMP: &str = "
layout(location = 0) out vec4 out_colour;
layout(location = 1) out vec4 out_mask;
uniform sampler2D fine;
uniform sampler2D mask;
uniform ivec2 from;
uniform float depth;
uniform float set;
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy) - from;
    float m = max(texelFetch(mask, at, 0).a, set);
    out_colour = vec4(texelFetch(fine, at, 0).rgb, 0.0);
    out_mask = vec4(0.0, 0.0, 0.0, m);
    gl_FragDepth = m > 0.5 ? 0.0 : depth;
}";

/// The depth picture again, from the mask bits.
const DEPTHS: &str = "
uniform sampler2D mask;
void main() {
    gl_FragDepth = texelFetch(mask, ivec2(gl_FragCoord.xy), 0).a > 0.5 ? 0.0 : 1.0;
}";

/// The picture, with its parts as a [`Frame`] has them.
const SHOW: &str = "
out vec4 out_colour;
uniform sampler2D fine;
uniform vec2 from;
uniform float size;
void main() {
    vec2 at = (gl_FragCoord.xy / size + from) / vec2(1024.0, 512.0);
    out_colour = vec4(texture(fine, at).bgr, 0.0);
}";

/// Depths between 0 and 1, all different in 24 bits.
const DEPTH_STEPS: u32 = 1 << 22;

/// Corners sent to the chip at once, at most.
const BATCH: usize = 3 * 4096;

/// A picture to draw into, or two at once, with their frame buffer.
struct Target {
    buffer: glow::Framebuffer,
    textures: Vec<glow::Texture>,
    w: usize,
    h: usize,
}

struct Programs {
    draw: glow::Program,
    paint: glow::Program,
    pack: glow::Program,
    stamp: glow::Program,
    depths: glow::Program,
    show: glow::Program,
}

pub struct Hard {
    // Its functions go before the context they are from.
    gl: Gl,
    scale: usize,
    programs: Programs,
    corners: (glow::VertexArray, glow::Buffer),
    boxes: (glow::VertexArray, glow::Buffer),
    /// Colours and mask bits.
    fine: Target,
    plain: Target,
    /// Only the depth picture of `fine`.
    depths: Target,
    /// Holds what is being copied.
    spare: Option<Target>,
    /// The picture for the television.
    shown: Option<Target>,
    /// `plain` is behind here.
    stale: Tiles,
    /// The processor's copy is behind here.
    newer: Tiles,
    batch: Vec<Corner>,
    kind: Option<Kind>,
    /// Where the batch draws.
    covers: Option<(i32, i32, i32, i32)>,
    /// How many depths have been used.
    depth: u32,
    _context: Context,
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: used on numbers and on `Corner`, which has no gaps.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), size_of_val(v)) }
}

/// Compile a program. `READ` goes before the parts that use it.
unsafe fn program(gl: &Gl, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let head = if gl.version().is_embedded {
        "#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp sampler2D;\n"
    } else {
        "#version 330 core\n"
    };
    unsafe {
        let program = gl.create_program()?;
        for (kind, text) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)] {
            let shader = gl.create_shader(kind)?;
            let read = if text.contains("read(") { READ } else { "" };
            gl.shader_source(shader, &format!("{head}{read}{text}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(format!("the graphics chip refuses a program: {}", gl.get_shader_info_log(shader)));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!("the graphics chip refuses a program: {}", gl.get_program_info_log(program)));
        }
        gl.use_program(Some(program));
        for (name, unit) in [("plain", 0), ("fine", 0), ("mask", 1)] {
            gl.uniform_1_i32(gl.get_uniform_location(program, name).as_ref(), unit);
        }
        Ok(program)
    }
}

impl Target {
    unsafe fn new(gl: &Gl, w: usize, h: usize, formats: &[u32]) -> Result<Self, String> {
        unsafe {
            let buffer = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
            let mut textures = Vec::new();
            for (i, &format) in formats.iter().enumerate() {
                let texture = gl.create_texture()?;
                textures.push(texture);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.tex_storage(w, h, format);
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER, Self::place(i, format), glow::TEXTURE_2D, Some(texture), 0,
                );
            }
            let colours = formats.iter().filter(|&&f| f != glow::DEPTH_COMPONENT24).count();
            let places = [glow::COLOR_ATTACHMENT0, glow::COLOR_ATTACHMENT1];
            gl.draw_buffers(if colours == 0 { &[glow::NONE] } else { &places[..colours] });
            if colours == 0 {
                gl.read_buffer(glow::NONE);
            }
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            let new = Self { buffer, textures, w, h };
            if status != glow::FRAMEBUFFER_COMPLETE || gl.get_error() != glow::NO_ERROR {
                new.delete(gl);
                return Err("the graphics chip has too little memory".into());
            }
            Ok(new)
        }
    }

    fn place(i: usize, format: u32) -> u32 {
        if format == glow::DEPTH_COMPONENT24 { glow::DEPTH_ATTACHMENT } else { glow::COLOR_ATTACHMENT0 + i as u32 }
    }

    /// Draw into it.
    unsafe fn bind(&self, gl: &Gl) {
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.buffer));
            gl.viewport(0, 0, self.w as i32, self.h as i32);
        }
    }

    /// Read from it in programs.
    unsafe fn read(&self, gl: &Gl) {
        unsafe {
            for (i, t) in self.textures.iter().enumerate().take(2) {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
            }
            gl.active_texture(glow::TEXTURE0);
        }
    }

    unsafe fn delete(&self, gl: &Gl) {
        unsafe {
            gl.delete_framebuffer(self.buffer);
            for t in &self.textures {
                gl.delete_texture(*t);
            }
        }
    }
}

/// An empty picture in the texture that is bound.
trait Storage {
    unsafe fn tex_storage(&self, w: usize, h: usize, format: u32);
}
impl Storage for Gl {
    unsafe fn tex_storage(&self, w: usize, h: usize, format: u32) {
        let (order, kind) = match format {
            glow::DEPTH_COMPONENT24 => (glow::DEPTH_COMPONENT, glow::UNSIGNED_INT),
            glow::RG8 => (glow::RG, glow::UNSIGNED_BYTE),
            _ => (glow::RGBA, glow::UNSIGNED_BYTE),
        };
        let filter = if format == glow::RGBA8 { glow::LINEAR } else { glow::NEAREST };
        unsafe {
            self.tex_image_2d(
                glow::TEXTURE_2D, 0, format as i32, w as i32, h as i32, 0, order, kind, PixelUnpackData::Slice(None),
            );
            for (name, v) in [
                (glow::TEXTURE_MIN_FILTER, filter),
                (glow::TEXTURE_MAG_FILTER, filter),
                (glow::TEXTURE_WRAP_S, glow::REPEAT),
                (glow::TEXTURE_WRAP_T, glow::REPEAT),
                (glow::TEXTURE_MAX_LEVEL, 0),
            ] {
                self.tex_parameter_i32(glow::TEXTURE_2D, name, v as i32);
            }
        }
    }
}

impl Hard {
    pub fn new(scale: usize) -> Result<Self, String> {
        let context = Context::new()?;
        // SAFETY: the context is current, here and in every method: there is
        // one at a time, and it stays on the thread that made it.
        unsafe {
            let gl = Gl::from_loader_function_cstr(|name| context.proc(name));
            let v = gl.version();
            if (v.major, v.minor) < if v.is_embedded { (3, 0) } else { (3, 3) } {
                return Err(format!("the graphics chip has only OpenGL {}.{}", v.major, v.minor));
            }
            let (w, h) = (VRAM_W * scale, VRAM_H * scale);
            if gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) < w as i32 {
                return Err(format!("the graphics chip cannot draw {scale} times finer"));
            }
            let programs = Programs {
                draw: program(&gl, DRAW_VERTEX, DRAW)?,
                paint: program(&gl, BOX_VERTEX, PAINT)?,
                pack: program(&gl, BOX_VERTEX, PACK)?,
                stamp: program(&gl, BOX_VERTEX, STAMP)?,
                depths: program(&gl, BOX_VERTEX, DEPTHS)?,
                show: program(&gl, BOX_VERTEX, SHOW)?,
            };
            let fine = Target::new(&gl, w, h, &[glow::RGBA8, glow::RGBA8])?;
            let depths = Target::new(&gl, w, h, &[glow::DEPTH_COMPONENT24])?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fine.buffer));
            let texture = Some(depths.textures[0]);
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_ATTACHMENT, glow::TEXTURE_2D, texture, 0);
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Err("the graphics chip cannot draw into such a picture".into());
            }
            let plain = Target::new(&gl, VRAM_W, VRAM_H, &[glow::RG8])?;

            let corners = (gl.create_vertex_array()?, gl.create_buffer()?);
            gl.bind_vertex_array(Some(corners.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners.1));
            let size = size_of::<Corner>() as i32;
            for (i, n, at) in [(0, 3, 0), (1, 2, 12), (2, 3, 20)] {
                gl.enable_vertex_attrib_array(i);
                gl.vertex_attrib_pointer_f32(i, n, glow::FLOAT, false, size, at);
            }
            gl.enable_vertex_attrib_array(3);
            gl.vertex_attrib_pointer_i32(3, 4, glow::UNSIGNED_INT, size, 32);
            let boxes = (gl.create_vertex_array()?, gl.create_buffer()?);
            gl.bind_vertex_array(Some(boxes.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(boxes.1));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);

            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::ALWAYS);
            gl.disable(glow::DITHER);
            Ok(Self {
                gl,
                scale,
                programs,
                corners,
                boxes,
                fine,
                plain,
                depths,
                spare: None,
                shown: None,
                stale: Tiles::default(),
                newer: Tiles::default(),
                batch: Vec::with_capacity(BATCH),
                kind: None,
                covers: None,
                depth: 0,
                _context: context,
            })
        }
    }

    /// Run `program` on rectangles of a picture of `w` by `h`.
    unsafe fn boxes(&self, program: glow::Program, rects: &[Rect], w: usize, h: usize) {
        let mut at: Vec<[f32; 2]> = Vec::with_capacity(rects.len() * 6);
        for r in rects {
            let x = |x: usize| x as f32 * 2.0 / w as f32 - 1.0;
            let y = |y: usize| y as f32 * 2.0 / h as f32 - 1.0;
            let (x0, x1, y0, y1) = (x(r.x), x(r.x + r.w), y(r.y), y(r.y + r.h));
            at.extend([[x0, y0], [x1, y0], [x0, y1], [x0, y1], [x1, y0], [x1, y1]]);
        }
        let gl = &self.gl;
        unsafe {
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(self.boxes.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.boxes.1));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&at), glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLES, 0, at.len() as i32);
        }
    }

    unsafe fn number(&self, program: glow::Program, name: &str, v: f32) {
        unsafe {
            self.gl.use_program(Some(program));
            self.gl.uniform_1_f32(self.gl.get_uniform_location(program, name).as_ref(), v);
        }
    }

    unsafe fn whole(&self, program: glow::Program, name: &str, v: i32) {
        unsafe {
            self.gl.use_program(Some(program));
            self.gl.uniform_1_i32(self.gl.get_uniform_location(program, name).as_ref(), v);
        }
    }

    /// The depth for the next thing drawn.
    fn next_depth(&mut self) -> f32 {
        if self.depth + 1 >= DEPTH_STEPS {
            self.flush();
            // SAFETY: as in `new`.
            unsafe {
                self.depths.bind(&self.gl);
                self.fine.read(&self.gl);
                self.boxes(self.programs.depths, &[Rect::ALL], VRAM_W, VRAM_H);
            }
            self.depth = 0;
        }
        self.depth += 1;
        1.0 - self.depth as f32 / DEPTH_STEPS as f32
    }

    /// Draw what has been collected.
    fn flush(&mut self) {
        let Some(kind) = self.kind.take() else { return };
        self.covers = None;
        let s = self.scale as i32;
        let gl = &self.gl;
        // SAFETY: as in `new`.
        unsafe {
            self.fine.bind(gl);
            self.plain.read(gl);
            gl.enable(glow::SCISSOR_TEST);
            let (w, h) = (kind.max.0 + 1 - kind.min.0, kind.max.1 + 1 - kind.min.1);
            gl.scissor(kind.min.0 * s, kind.min.1 * s, w * s, h * s);
            gl.enable(glow::BLEND);
            gl.blend_func_separate(glow::ONE, glow::SRC_ALPHA, glow::ONE, glow::ZERO);
            gl.depth_func(if kind.check_mask { glow::LESS } else { glow::ALWAYS });
            gl.bind_vertex_array(Some(self.corners.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.corners.1));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&self.batch), glow::STREAM_DRAW);
            let passes: &[i32] = match (kind.takes, kind.textured) {
                (false, _) => &[0],
                (true, false) => &[2],
                (true, true) => &[1, 2],
            };
            for &only in passes {
                self.whole(self.programs.draw, "only", only);
                let how = if only == 2 { glow::FUNC_REVERSE_SUBTRACT } else { glow::FUNC_ADD };
                gl.blend_equation_separate(how, glow::FUNC_ADD);
                gl.draw_arrays(glow::TRIANGLES, 0, self.batch.len() as i32);
            }
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.depth_func(glow::ALWAYS);
        }
        self.batch.clear();
    }

    /// Bring `plain` up to date in `r`, which goes over no edge.
    fn refresh(&mut self, r: Rect) {
        if !self.stale.any(r) {
            return;
        }
        self.flush();
        let runs = self.stale.take(r);
        // SAFETY: as in `new`.
        unsafe {
            self.plain.bind(&self.gl);
            self.fine.read(&self.gl);
            self.whole(self.programs.pack, "scale", self.scale as i32);
            self.boxes(self.programs.pack, &runs, VRAM_W, VRAM_H);
        }
    }

    /// Get ready to draw in the pixels from `low` up to `high`, with texels
    /// from `texels` (first and last). Returns the start of a corner, or
    /// `None` when nothing would be seen.
    fn begin(&mut self, ink: &Ink, low: (i32, i32), high: (i32, i32), texels: [i32; 4], free: bool) -> Option<Corner> {
        let (x0, y0) = (low.0.max(ink.min.0), low.1.max(ink.min.1));
        let (x1, y1) = (high.0.min(ink.max.0 + 1), high.1.min(ink.max.1 + 1));
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        let textured = ink.depth != 3;
        if textured {
            let whole = free || (ink.and, ink.or) != ((255, 255), (0, 0));
            let [u0, v0, u1, v1] = if whole { [0, 0, 255, 255] } else { texels }.map(|v| v as usize);
            let shift = 2 - ink.depth as usize;
            let (u0, u1) = (u0 >> shift, u1 >> shift);
            let page = Rect { x: ink.page.0 + u0, y: ink.page.1 + v0, w: u1 - u0 + 1, h: v1 - v0 + 1 };
            page.parts().for_each(|r| self.refresh(r));
            if ink.depth < 2 {
                let w = if ink.depth == 0 { 16 } else { 256 };
                Rect { x: ink.clut.0, y: ink.clut.1, w, h: 1 }.parts().for_each(|r| self.refresh(r));
            }
        }
        let takes = ink.semi && ink.blend == 2;
        let kind = Kind { min: ink.min, max: ink.max, check_mask: ink.check_mask, takes, textured: textured && takes };
        // Such a thing is drawn in two goes. Nothing may come between them.
        let over = self.covers.is_some_and(|c| x0 < c.2 && c.0 < x1 && y0 < c.3 && c.1 < y1);
        if self.kind != Some(kind) || self.batch.len() >= BATCH || kind.textured && over {
            self.flush();
        }
        let depth = self.next_depth();
        self.kind = Some(kind);
        let c = self.covers.unwrap_or((x0, y0, x1, y1));
        self.covers = Some((c.0.min(x0), c.1.min(y0), c.2.max(x1), c.3.max(y1)));
        let r = Rect { x: x0 as usize, y: y0 as usize, w: (x1 - x0) as usize, h: (y1 - y0) as usize };
        self.stale.mark(r);
        self.newer.mark(r);
        let flag = |on: bool, bit: u32| if on { bit } else { 0 };
        let how = ink.depth
            | flag(ink.raw, RAW)
            | flag(ink.semi, SEMI)
            | flag(ink.set_mask, SET_MASK)
            | ink.blend << 5
            | flag(free, FREE)
            | (ink.page.0 as u32 / 64) << 8
            | (ink.page.1 as u32 / 256) << 12;
        let clut = ink.clut.0 as u32 | (ink.clut.1 as u32) << 16;
        let window = u32::from_le_bytes([ink.and.0, ink.and.1, ink.or.0, ink.or.1]);
        let limits = u32::from_le_bytes(texels.map(|v| v as u8));
        Some(Corner { x: 0.0, y: 0.0, depth, u: 0.0, v: 0.0, colour: [0.0; 3], info: [how, clut, window, limits] })
    }

    /// Four corners, in the order of the GPU: two rows of two.
    fn four(&mut self, c: [Corner; 4]) {
        self.batch.extend([c[0], c[1], c[2], c[2], c[1], c[3]]);
    }

    /// Let the drawing see new pixels of `plain`.
    fn paint(&mut self, r: Rect) {
        let depth = self.next_depth();
        // SAFETY: as in `new`.
        unsafe {
            self.fine.bind(&self.gl);
            self.plain.read(&self.gl);
            self.whole(self.programs.paint, "scale", self.scale as i32);
            self.number(self.programs.paint, "depth", depth);
            self.boxes(self.programs.paint, &[r], VRAM_W, VRAM_H);
        }
    }
}

impl Renderer for Hard {
    fn triangle(&mut self, ink: &Ink, v: &[Vertex; 3]) {
        let range = |f: fn(&Vertex) -> i32| {
            let v = v.each_ref().map(f);
            (v[0].min(v[1]).min(v[2]), v[0].max(v[1]).max(v[2]))
        };
        let (x, y, tu, tv) = (range(|v| v.x), range(|v| v.y), range(|v| v.u), range(|v| v.v));
        let Some(start) = self.begin(ink, (x.0, y.0), (x.1, y.1), [tu.0, tv.0, tu.1, tv.1], false) else { return };
        let area = crate::raster::area(v) as f32;
        // The console takes colour and texel at the corner of a pixel, rounded.
        // So there, half a pixel up and left of its middle, the value must be
        // half a texel more. That is the same for both directions of a texture.
        let shift = |f: &dyn Fn(&Vertex) -> i32| {
            let [a, b, c] = v.each_ref().map(|v| (v.x, v.y, f(v)));
            let dx = (b.2 - a.2) * (c.1 - b.1) - (c.2 - b.2) * (b.1 - a.1);
            let dy = (b.0 - a.0) * (c.2 - b.2) - (c.0 - b.0) * (b.2 - a.2);
            0.5 - (dx + dy) as f32 / area / 2.0
        };
        let (su, sv) = (shift(&|v| v.u), shift(&|v| v.v));
        let light: [f32; 3] = std::array::from_fn(|i| shift(&|v| v.c[i]) - 0.5);
        for v in v {
            self.batch.push(Corner {
                x: v.x as f32,
                y: v.y as f32,
                u: v.u as f32 + su,
                v: v.v as f32 + sv,
                colour: std::array::from_fn(|i| v.c[i] as f32 + light[i]),
                ..start
            });
        }
    }

    fn rectangle(&mut self, ink: &Ink, at: Vertex, w: i32, h: i32, flip: (bool, bool)) {
        let (x1, y1) = (at.x + w, at.y + h);
        let along = |v: i32, n: i32, flip: bool| if flip { (v + 1, v + 1 - n) } else { (v, v + n) };
        let (u0, u1) = along(if flip.0 { at.u | 1 } else { at.u }, w, flip.0);
        let (v0, v1) = along(at.v, h, flip.1);
        let texels = [u0.min(u1), v0.min(v1), u0.max(u1) - 1, v0.max(v1) - 1];
        let free = texels.iter().any(|v| !(0..256).contains(v));
        let Some(start) = self.begin(ink, (at.x, at.y), (x1, y1), texels.map(|v| v & 255), free) else { return };
        let corner = |x: i32, y: i32, u: i32, v: i32| Corner {
            x: x as f32,
            y: y as f32,
            u: u as f32,
            v: v as f32,
            colour: at.c.map(|c| c as f32),
            ..start
        };
        self.four([corner(at.x, at.y, u0, v0), corner(x1, at.y, u1, v0), corner(at.x, y1, u0, v1), corner(x1, y1, u1, v1)]);
    }

    fn line(&mut self, ink: &Ink, a: Vertex, b: Vertex) {
        let (dx, dy) = ((b.x - a.x).abs(), (b.y - a.y).abs());
        if dx >= 1024 || dy >= 512 {
            return;
        }
        // One pixel thick, and with both ends.
        let flat = dx >= dy;
        let (a, b) = if flat && a.x > b.x || !flat && a.y > b.y { (b, a) } else { (a, b) };
        let low = (a.x.min(b.x), a.y.min(b.y));
        let high = (a.x.max(b.x) + 1, a.y.max(b.y) + 1);
        let Some(start) = self.begin(ink, low, high, [0; 4], true) else { return };
        let corner = |p: &Vertex, x: i32, y: i32| {
            Corner { x: (p.x + x) as f32, y: (p.y + y) as f32, colour: p.c.map(|c| c as f32), ..start }
        };
        self.four(if flat {
            [corner(&a, 0, 0), corner(&b, 1, 0), corner(&a, 0, 1), corner(&b, 1, 1)]
        } else {
            [corner(&a, 0, 0), corner(&a, 1, 0), corner(&b, 0, 1), corner(&b, 1, 1)]
        });
    }

    fn fill(&mut self, colour: [i32; 3], to: Rect) {
        let ink = Ink {
            depth: 3,
            page: (0, 0),
            clut: (0, 0),
            and: (255, 255),
            or: (0, 0),
            raw: false,
            semi: false,
            blend: 0,
            set_mask: false,
            check_mask: false,
            min: (0, 0),
            max: (VRAM_W as i32 - 1, VRAM_H as i32 - 1),
        };
        let c = colour.map(|c| c << 3 | c >> 2);
        for r in to.parts() {
            let at = Vertex { x: r.x as i32, y: r.y as i32, c, u: 0, v: 0 };
            self.rectangle(&ink, at, r.w as i32, r.h as i32, (false, false));
        }
    }

    fn copy(&mut self, from: Rect, to: Rect, set_mask: bool) -> bool {
        let inside = |r: Rect| r.x + r.w <= VRAM_W && r.y + r.h <= VRAM_H;
        if !inside(from) || !inside(to) || !self.newer.any(from) {
            return false;
        }
        self.flush();
        let s = self.scale;
        let (w, h) = (from.w * s, from.h * s);
        let depth = self.next_depth();
        // SAFETY: as in `new`.
        unsafe {
            if self.spare.as_ref().is_none_or(|t| t.w < w || t.h < h) {
                let (old_w, old_h) = self.spare.as_ref().map_or((0, 0), |t| (t.w, t.h));
                if let Some(old) = self.spare.take() {
                    old.delete(&self.gl);
                }
                match Target::new(&self.gl, w.max(old_w), h.max(old_h), &[glow::RGBA8, glow::RGBA8]) {
                    Ok(t) => self.spare = Some(t),
                    Err(_) => return false,
                }
            }
            let (gl, Some(spare)) = (&self.gl, &self.spare) else { return false };
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fine.buffer));
            for (i, texture) in spare.textures.iter().enumerate() {
                gl.read_buffer(glow::COLOR_ATTACHMENT0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*texture));
                let (x, y) = ((from.x * s) as i32, (from.y * s) as i32);
                gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, x, y, w as i32, h as i32);
            }
            gl.read_buffer(glow::COLOR_ATTACHMENT0);
            self.fine.bind(gl);
            spare.read(gl);
            let p = self.programs.stamp;
            self.number(p, "depth", depth);
            self.number(p, "set", set_mask as u32 as f32);
            gl.uniform_2_i32(gl.get_uniform_location(p, "from").as_ref(), (to.x * s) as i32, (to.y * s) as i32);
            self.boxes(p, &[to], VRAM_W, VRAM_H);
        }
        self.stale.mark(to);
        self.newer.mark(to);
        true
    }

    fn settle(&mut self, vram: &mut Vram, part: Rect) {
        for r in part.parts() {
            if !self.newer.any(r) {
                continue;
            }
            self.refresh(r);
            let runs = self.newer.take(r);
            let (x0, x1) = (runs.iter().map(|r| r.x).min().unwrap(), runs.iter().map(|r| r.x + r.w).max().unwrap());
            let (y0, y1) = (runs[0].y, runs[runs.len() - 1].y + TILE);
            // One look at the chip, which has to finish everything for it.
            let mut pixels = vec![0u8; (x1 - x0) * (y1 - y0) * 4];
            // SAFETY: as in `new`, and `pixels` has the size asked for.
            unsafe {
                self.plain.bind(&self.gl);
                self.gl.read_pixels(
                    x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32, glow::RGBA, glow::UNSIGNED_BYTE,
                    PixelPackData::Slice(Some(&mut pixels)),
                );
            }
            let pixels = pixels.as_chunks::<4>().0;
            for r in runs {
                for y in r.y..r.y + r.h {
                    let from = &pixels[(y - y0) * (x1 - x0) + r.x - x0..][..r.w];
                    for (to, p) in vram[y * VRAM_W + r.x..][..r.w].iter_mut().zip(from) {
                        *to = u16::from_le_bytes([p[0], p[1]]);
                    }
                }
            }
        }
    }

    fn upload(&mut self, vram: &Vram, part: Rect) {
        self.flush();
        for r in part.parts() {
            // SAFETY: as in `new`. The last row read ends in `vram`.
            unsafe {
                let gl = &self.gl;
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.plain.textures[0]));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 2);
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, VRAM_W as i32);
                let pixels = bytes(&vram[r.y * VRAM_W + r.x..]);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D, 0, r.x as i32, r.y as i32, r.w as i32, r.h as i32, glow::RG, glow::UNSIGNED_BYTE,
                    PixelUnpackData::Slice(Some(pixels)),
                );
            }
            self.paint(r);
            self.stale.clear_inside(r);
            self.newer.clear_inside(r);
        }
    }

    fn show(&mut self, view: &View) {
        self.flush();
        // With 480 lines half as fine, and so smoother, is fine enough.
        let size = if view.tall { (self.scale / 2).max(1) } else { self.scale };
        let (w, h) = (view.w * size, view.h * size);
        let (x, y, shown, rows) = view.at;
        let clip = |v: i32, most: usize| v.clamp(0, most as i32) as usize;
        let (x0, x1) = (clip(x, view.w), clip(x + shown, view.w));
        let (y0, y1) = (clip(y, view.h), clip(y + rows, view.h));
        // SAFETY: as in `new`.
        unsafe {
            if self.shown.as_ref().is_none_or(|t| (t.w, t.h) != (w, h)) {
                if let Some(old) = self.shown.take() {
                    old.delete(&self.gl);
                }
                self.shown = Target::new(&self.gl, w, h, &[glow::RGBA8]).ok();
            }
            let (gl, Some(target)) = (&self.gl, &self.shown) else { return };
            target.bind(gl);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if x0 < x1 && y0 < y1 {
                self.fine.read(gl);
                let p = self.programs.show;
                self.number(p, "size", size as f32);
                let from = ((view.from.0 as i32 - x) as f32, (view.from.1 as i32 - y) as f32);
                gl.uniform_2_f32(gl.get_uniform_location(p, "from").as_ref(), from.0, from.1);
                self.boxes(p, &[Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }], view.w, view.h);
            }
        }
    }

    fn picture(&mut self, frame: &mut Frame) {
        let Some(target) = &self.shown else { return };
        (frame.w, frame.h) = (target.w, target.h);
        frame.pixels.resize(target.w * target.h, 0);
        // SAFETY: as in `new`. The slice is the pixels' own memory.
        unsafe {
            let out = std::slice::from_raw_parts_mut(frame.pixels.as_mut_ptr().cast::<u8>(), frame.pixels.len() * 4);
            target.bind(&self.gl);
            let (w, h) = (target.w as i32, target.h as i32);
            self.gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, PixelPackData::Slice(Some(out)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::Gpu;

    /// A GPU that draws on the graphics chip, and one that does not. `None`
    /// where there is no OpenGL, which is said.
    fn both(scale: u32) -> Option<[Gpu; 2]> {
        let mut hard = Gpu::new();
        if let Err(e) = hard.accelerate(scale) {
            assert!(std::env::var_os("EZPS_NEED_GL").is_none(), "{e}");
            eprintln!("NOT TESTED, no OpenGL here: {e}");
            return None;
        }
        Some([hard, Gpu::new()])
    }

    fn send(gpus: &mut [Gpu; 2], words: &[u32]) {
        for g in gpus {
            words.iter().for_each(|&w| g.write(w));
        }
    }

    fn random(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    /// Pixels that differ by more than `off` in a part, or in the mask bit.
    fn different(gpus: &mut [Gpu; 2], off: i32) -> usize {
        gpus[0].settle();
        let part = |p: u16, i: u32| (p >> (i * 5) & 31) as i32;
        let far = |a: u16, b: u16| (0..3).any(|i| (part(a, i) - part(b, i)).abs() > off) || (a ^ b) & 0x8000 != 0;
        gpus[0].vram.iter().zip(gpus[1].vram.iter()).filter(|(a, b)| far(**a, **b)).count()
    }

    /// Noise in the right half of the memory, for textures and palettes, and
    /// the left half as the drawing area.
    fn noise(gpus: &mut [Gpu; 2], seed: &mut u32) {
        let mut words = vec![0xa000_0000, 512, 512 << 16 | 512];
        words.extend((0..512 * 256).map(|_| random(seed)));
        words.extend([0xe300_0000, 0xe400_0000 | 511 | 511 << 10]);
        send(gpus, &words);
    }

    #[test]
    fn uploads_fills_and_copies_are_exact() {
        for scale in [2, 4] {
            let Some(mut gpus) = both(scale) else { return };
            let seed = &mut 1;
            noise(&mut gpus, seed);
            assert_eq!(different(&mut gpus, 0), 0);
            send(&mut gpus, &[0x0212_3456, 32 << 16 | 64, 50 << 16 | 40]);
            // A copy of what the processor has, one of what was drawn with the
            // mask bits set, one that keeps masked pixels, and one over the edge.
            send(&mut gpus, &[0x8000_0000, 700, 40 << 16 | 70, 100 << 16 | 99]);
            send(&mut gpus, &[0xe600_0001, 0x8000_0000, 40 << 16 | 70, 45 << 16 | 75, 60 << 16 | 60]);
            send(&mut gpus, &[0xe600_0002, 0x8000_0000, 600, 40 << 16 | 70, 80 << 16 | 80]);
            send(&mut gpus, &[0xe600_0000, 0x8000_0000, 40 << 16 | 70, 500 << 16 | 1000, 80 << 16 | 80]);
            assert_eq!(different(&mut gpus, 0), 0, "at {scale}x");
            // And reading it back the way a game does.
            for g in &mut gpus {
                [0xc000_0000, 40 << 16 | 70, 80 << 16 | 80].iter().for_each(|&w| g.write(w));
            }
            for _ in 0..3200 {
                assert_eq!(gpus[0].read(), gpus[1].read());
            }
        }
    }

    /// Sprites: every kind of texture, both flips, the window, every way to
    /// mix, the mask bit. At a whole number of dots a pixel they are the same
    /// as the console's, but for the last bit of a mixture.
    #[test]
    fn sprites_are_those_of_the_console() {
        for (scale, mixed) in [(2, false), (2, true), (4, true)] {
            let Some(mut gpus) = both(scale) else { return };
            let seed = &mut 7;
            noise(&mut gpus, seed);
            let count = if mixed { 160 } else { 600 };
            for i in 0..count {
                // Mixtures of mixtures add up what the console rounds away. So
                // each is on a ground that is the same for both.
                if mixed {
                    let same = random(seed) & 0xff_ffff;
                    send(&mut gpus, &[0x0200_0000 | same, 0, 511 << 16 | 512]);
                }
                let r = random(seed);
                // Pages 8 to 11 are noise to their ends.
                send(&mut gpus, &[0xe100_0008 | r & 0x3073 | (r % 3) << 7]);
                send(&mut gpus, &[0xe200_0000 | if i % 4 == 0 { random(seed) & 0xf_ffff } else { 0 }]);
                send(&mut gpus, &[0xe600_0000 | if i % 3 == 0 { random(seed) & 3 } else { 0 }]);
                let clut = ((random(seed) & 0x1ff) << 6) | (32 + (random(seed) & 15));
                let (at, size) = (random(seed) & 0x1ff_01ff, random(seed) & 0x3f_003f);
                let op = if i % 5 == 0 { 0x60 } else { 0x64 } | (random(seed) & if mixed { 3 } else { 1 });
                let mut words = vec![op << 24 | random(seed) & 0xff_ffff, at];
                if op & 4 != 0 {
                    words.push(clut << 16 | random(seed) & 0xffff);
                }
                words.push(size);
                send(&mut gpus, &words);
                if mixed && i % 8 == 0 || i == count - 1 {
                    // The colour and the mixture are each rounded once.
                    let off = 1 + mixed as i32;
                    assert_eq!(different(&mut gpus, off), 0, "after {i} at {scale}x, mixed: {mixed}, {words:x?}");
                }
            }
        }
    }

    /// What was drawn is a texture and a palette for the next thing.
    #[test]
    fn drawings_can_be_textures() {
        let Some(mut gpus) = both(4) else { return };
        let seed = &mut 3;
        noise(&mut gpus, seed);
        for i in 0..40 {
            // Draw a piece of noise into the left half, then use it from there.
            send(&mut gpus, &[0xe100_010a, 0x6500_0000, (64 << 16) | (i * 8), random(seed) & 0xffff, 32 << 16 | 32]);
            send(&mut gpus, &[0xe100_0100, 0x6500_0000, (300 << 16) | (i * 8), 64 << 8 | (i * 6) & 255, 32 << 16 | 32]);
            send(&mut gpus, &[0xe100_0008, 0x6500_0000, (400 << 16) | (i * 8), (64 + i) << 22, 32 << 16 | 32]);
        }
        assert_eq!(different(&mut gpus, 0), 0);
    }

    /// Triangles: the inside is as the console's. The edges are finer.
    #[test]
    fn triangles_have_the_right_colours_and_texels() {
        let Some(mut gpus) = both(2) else { return };
        let seed = &mut 9;
        noise(&mut gpus, seed);
        // A texture on a square, the four ways round, at its own size.
        for (i, [u0, v0, u1, v1]) in [[0, 0, 64, 64], [63, 0, -1, 64], [0, 63, 64, -1], [63, 63, -1, -1]].into_iter().enumerate() {
            let at = |x: i32, y: i32| (y as u32) << 16 | (i as i32 * 80 + x) as u32;
            let t = |u: i32, v: i32, top: u32| top << 16 | ((v + 64) as u32) << 8 | (u + 64) as u32;
            send(&mut gpus, &[
                0x2d80_8080, at(0, 0), t(u0, v0, 0), at(64, 0), t(u1, v0, 0x10a), at(0, 64), t(u0, v1, 0), at(64, 64), t(u1, v1, 0),
            ]);
        }
        assert_eq!(different(&mut gpus, 0), 0);
        // Light from corner to corner.
        send(&mut gpus, &[0x3000_00ff, 200 << 16 | 10, 0x00ff_00ff, 210 << 16 | 400, 0x0000_ff00, 500 << 16 | 60]);
        let n = different(&mut gpus, 1);
        // Where both drew, both drew the same.
        let part = |p: u16, i: u32| (p >> (i * 5) & 31) as i32;
        let far = |a: u16, b: u16| (0..3).any(|i| (part(a, i) - part(b, i)).abs() > 1);
        let pairs = gpus[0].vram.iter().zip(gpus[1].vram.iter()).filter(|(a, b)| **a != 0 && **b != 0);
        assert_eq!(pairs.filter(|(a, b)| far(**a, **b)).count(), 0);
        // And its edges are one pixel off at most. They are 1100 long.
        assert!(n < 1100, "{n} pixels differ, more than the edges have");
    }

    #[test]
    fn the_picture_is_finer_and_in_its_place() {
        let Some(mut gpus) = both(4) else { return };
        send(&mut gpus, &[0xe300_0000, 0xe400_0000 | 511 << 10 | 511, 0x6000_00ff, 100 << 16 | 40, 20 << 16 | 30]);
        for g in &mut gpus {
            for w in [0x0300_0000, 0x0800_0001, 0x0500_0000 | 8 << 10 | 16, 0x0600_0000 | 0x260 | 0xc60 << 12] {
                g.control(w);
            }
            g.show();
            g.fetch();
        }
        let [hard, soft] = gpus.map(|g| g.frame);
        assert_eq!((soft.w, soft.h, hard.w, hard.h), (320, 240, 1280, 960));
        for (i, &p) in hard.pixels.iter().enumerate() {
            assert_eq!(p, soft.pixels[i / 1280 / 4 * 320 + i % 1280 / 4], "at {}, {}", i % 1280, i / 1280);
        }
        assert!(soft.pixels.contains(&0xff_0000));
    }

    /// Saving takes what the chip has drawn along, and loading shows it.
    #[test]
    fn switching_over_keeps_the_memory() {
        let Some(mut gpus) = both(2) else { return };
        send(&mut gpus, &[0xe300_0000, 0xe400_0000 | 511 << 10 | 511, 0x6000_80f8, 100 << 16 | 40, 20 << 16 | 30]);
        gpus[0].accelerate(4).unwrap();
        assert_eq!(gpus[0].vram[110 * VRAM_W + 50], 0x021f);
        send(&mut gpus, &[0x60f8_0000, 100 << 16 | 60, 20 << 16 | 30]);
        gpus[0].accelerate(0).unwrap();
        assert!(gpus[0].vram == gpus[1].vram);
    }
}
