//! The mouse pointer of a KMS capture: blended into the target after the
//! picture, only over its own rectangle. A hidden pointer costs nothing.

use super::*;
use crate::gpu::DmaBufCursor;

const GL_BGRA: u32 = 0x80E1;
const GL_BLEND: u32 = 0x0BE2;
const GL_SCISSOR_TEST: u32 = 0x0C11;
const GL_ONE: u32 = 1;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;

/// The colors of `NV12_FS` for a premultiplied source. The offset counts
/// only as much as the pointer covers the picture.
const CURSOR_FS: &str = "#version 330
uniform sampler2D src;
uniform vec4 rect;
uniform int rows;
uniform int order;
layout(location = 0) out vec4 o;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    bool luma = order != 0 || p.y < rows;
    vec2 at = luma ? gl_FragCoord.xy : vec2(p.x | 1, (p.y - rows) * 2 + 1);
    vec2 t = (at - rect.xy) / rect.zw;
    if (any(lessThan(t, vec2(0.0))) || any(greaterThan(t, vec2(1.0)))) discard;
    vec4 c = texture(src, t);
    if (order != 0) {
        o = order == 1 ? c : c.bgra;
        return;
    }
    float v;
    if (luma) {
        v = dot(c.rgb, vec3(0.2126, 0.7152, 0.0722)) * (219.0 / 255.0) + c.a * 16.0 / 255.0;
    } else {
        vec3 k = (p.x & 1) == 0 ? vec3(-0.114572, -0.385428, 0.5)
                                : vec3(0.5, -0.454153, -0.045847);
        v = dot(c.rgb, k) * (224.0 / 255.0) + c.a * 128.0 / 255.0;
    }
    o = vec4(v, 0.0, 0.0, c.a);
}
\0";

/// What the target holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Nv12 = 0,
    /// R, G, B, A bytes.
    Rgb = 1,
    /// B, G, R, A bytes.
    Bgr = 2,
}

/// The GL functions that only this pass needs.
struct Fns {
    enable: unsafe extern "C" fn(u32),
    disable: unsafe extern "C" fn(u32),
    blend_func: unsafe extern "C" fn(u32, u32),
    scissor: unsafe extern "C" fn(i32, i32, i32, i32),
    uniform4f: unsafe extern "C" fn(i32, f32, f32, f32, f32),
}

pub(super) struct CursorPass {
    fns: Fns,
    pub(super) program: u32,
    pub(super) texture: u32,
    loc_rect: i32,
    loc_rows: i32,
    loc_order: i32,
    /// The image in `texture`.
    serial: Option<u64>,
}

/// The target areas that a pointer at `rect` (pixels: left, top, width,
/// height) can touch: x, y, width, height of the Y part and of the CbCr part
/// of an NV12 target of `size` (its rows of Y).
fn areas(rect: [f32; 4], size: (u32, u32)) -> [[i32; 4]; 2] {
    let (w, h) = (size.0 as f32, size.1 as f32);
    // Even edges: a CbCr pair covers 2x2 pixels.
    let down = |v: f32, max: f32| (v.clamp(0.0, max) / 2.0).floor() as i32 * 2;
    let up = |v: f32, max: f32| (v.clamp(0.0, max) / 2.0).ceil() as i32 * 2;
    let (x0, y0) = (down(rect[0], w), down(rect[1], h));
    let (x1, y1) = (up(rect[0] + rect[2], w), up(rect[1] + rect[3], h));
    let rows = size.1 as i32;
    [
        [x0, y0, x1 - x0, y1 - y0],
        [x0, rows + y0 / 2, x1 - x0, (y1 - y0) / 2],
    ]
}

impl Gl {
    fn cursor_pass(&self, f: &ShaderFns) -> Result<CursorPass, ImportError> {
        let gpa = self.display.egl.get_proc_address;
        let fns = Fns {
            enable: load!(proc gpa, "glEnable"),
            disable: load!(proc gpa, "glDisable"),
            blend_func: load!(proc gpa, "glBlendFunc"),
            scissor: load!(proc gpa, "glScissor"),
            uniform4f: load!(proc gpa, "glUniform4f"),
        };
        let program = link_program(f, CURSOR_FS)?;
        let mut texture = 0;
        // SAFETY: the context is current; the names belong to it. `src`
        // stays 0, the texture unit of the draw.
        let (loc_rect, loc_rows, loc_order) = unsafe {
            (self.fns.gen_textures)(1, &mut texture);
            (
                (f.get_uniform_location)(program, c"rect".as_ptr()),
                (f.get_uniform_location)(program, c"rows".as_ptr()),
                (f.get_uniform_location)(program, c"order".as_ptr()),
            )
        };
        Ok(CursorPass {
            fns,
            program,
            texture,
            loc_rect,
            loc_rows,
            loc_order,
            serial: None,
        })
    }

    /// Draws `c` on the picture in the target, whose output size is `w` x
    /// `h`. The context is current.
    pub(super) fn draw_cursor(&mut self, c: &DmaBufCursor<'_>, w: u32, h: u32, order: Order) {
        let Some(mut n) = self.nv12.take() else {
            return;
        };
        if !n.cursor_off
            && let Err(e) = self.draw_cursor_with(&mut n, c, (w, h), order)
        {
            log::warn!("clips have no mouse pointer: {e}");
            n.cursor_off = true;
        }
        self.nv12 = Some(n);
    }

    fn draw_cursor_with(
        &self,
        n: &mut Nv12,
        c: &DmaBufCursor<'_>,
        (w, h): (u32, u32),
        order: Order,
    ) -> Result<(), ImportError> {
        if c.pixels.len() != c.width as usize * c.height as usize * 4 || c.pixels.is_empty() {
            return err("bad pointer image");
        }
        if n.cursor.is_none() {
            n.cursor = Some(self.cursor_pass(&n.f)?);
        }
        let (f, g) = (&n.f, &self.fns);
        let pass = n.cursor.as_mut().expect("the pass is set");
        let (sw, sh) = (w as f32, h as f32);
        let [x, y, rw, rh] = c.rect;
        let rect = [x * sw, y * sh, rw * sw, rh * sh];
        let size = nv12_size(w, h);
        // SAFETY: the context is current; the program, the textures, the
        // vertex array and the framebuffer belong to it. `pixels` has
        // width * height * 4 bytes (checked above). The state that this
        // turns on is off again at the end.
        unsafe {
            (f.active_texture)(GL_TEXTURE0);
            (g.bind_texture)(GL_TEXTURE_2D, pass.texture);
            if pass.serial != Some(c.serial) {
                for (name, value) in [
                    (GL_TEXTURE_MIN_FILTER, GL_LINEAR),
                    (GL_TEXTURE_MAG_FILTER, GL_LINEAR),
                    (GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE),
                    (GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE),
                ] {
                    (g.tex_parameteri)(GL_TEXTURE_2D, name, value);
                }
                (g.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA8,
                    c.width as i32,
                    c.height as i32,
                    0,
                    GL_BGRA,
                    GL_UNSIGNED_BYTE,
                    c.pixels.as_ptr().cast(),
                );
                pass.serial = Some(c.serial);
            }
            (f.use_program)(pass.program);
            (f.bind_vertex_array)(n.vao);
            (pass.fns.uniform4f)(pass.loc_rect, rect[0], rect[1], rect[2], rect[3]);
            (f.uniform1i)(pass.loc_rows, size.1 as i32);
            (f.uniform1i)(pass.loc_order, order as i32);
            (g.bind_framebuffer)(GL_FRAMEBUFFER, self.draw_fbo);
            (f.viewport)(0, 0, self.size.0 as i32, self.size.1 as i32);
            (pass.fns.enable)(GL_BLEND);
            (pass.fns.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (pass.fns.enable)(GL_SCISSOR_TEST);
            // The second area is the CbCr part of NV12.
            let areas = areas(rect, size);
            let n_areas = if order == Order::Nv12 { 2 } else { 1 };
            for &[x, y, w, h] in &areas[..n_areas] {
                (pass.fns.scissor)(x, y, w, h);
                (f.draw_arrays)(GL_TRIANGLES, 0, 3);
            }
            (pass.fns.disable)(GL_SCISSOR_TEST);
            (pass.fns.disable)(GL_BLEND);
            (g.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (g.bind_texture)(GL_TEXTURE_2D, 0);
            (f.bind_vertex_array)(0);
            (f.use_program)(0);
        }
        self.gl_error("pointer pass")
    }
}

#[cfg(test)]
mod tests {
    use super::areas;

    #[test]
    fn pointer_areas_in_the_nv12_target() {
        let size = (1920, 1080);
        assert_eq!(
            areas([100.0, 50.0, 64.0, 64.0], size),
            [[100, 50, 64, 64], [100, 1105, 64, 32]]
        );
        // Odd edges grow to the whole 2x2 blocks.
        assert_eq!(
            areas([101.0, 51.0, 3.0, 3.0], size),
            [[100, 50, 4, 4], [100, 1105, 4, 2]]
        );
        // Over the edges of the picture.
        assert_eq!(
            areas([-10.0, 1070.0, 64.0, 64.0], size),
            [[0, 1070, 54, 10], [0, 1615, 54, 5]]
        );
        // Outside: nothing to draw.
        let [y, uv] = areas([3000.0, 0.0, 64.0, 64.0], size);
        assert_eq!((y[2], uv[2]), (0, 0));
    }
}
