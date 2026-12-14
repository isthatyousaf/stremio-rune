//! Convert mpv's normalized linear picture into the units of the window.
//! Both paths take their input from the same 16-bit floating-point picture.
//! Never read linear HDR pixels into an eight-bit sRGB buffer directly.
use glow::HasContext;

use super::{Context, Target};

const VERTEX: &str = r#"#version 420 core
void main() {
    vec2 pos = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(pos * 2.0 - 1.0, 0.0, 1.0);
}"#;

const FRAGMENT: &str = r#"#version 420 core
layout(binding = 0) uniform sampler2D picture;
uniform int output_mode;
uniform float peak;
out vec4 color;
void main() {
    vec3 c = texelFetch(picture, ivec2(gl_FragCoord.xy), 0).rgb;
    // mpv can return NaN for black when its tone mapper divides by the
    // brightest channel. Keep invalid light values out of the compositor.
    if (any(isnan(c)) || any(isinf(c))) {
        c = vec3(0.0);
    }
    if (output_mode == 2) {
        // Rune converts BT.2020 primaries to extended sRGB in its compositor.
        // 1.0 is 203 cd/m² for mpv linear light and 80 cd/m² for scRGB.
        color = vec4(c * (203.0 / 80.0), 1.0);
    } else {
        // The consumer couldn't import the floating-point buffer. Convert
        // Rec.2020 to sRGB and roll highlights off at the selected peak.
        mat3 rec709 = mat3(
            1.660491, -0.12455048, -0.018150764,
            -0.5876411, 1.1328999, -0.1005789,
            -0.07284986, -0.008349422, 1.1187297);
        c = max(rec709 * c, vec3(0.0));
        if (output_mode == 1) {
            float l = max(c.r, max(c.g, c.b));
            c *= (1.0 + l / (peak * peak)) / (1.0 + l);
        }
        c = mix(12.92 * c, 1.055 * pow(c, vec3(1.0/2.4)) - 0.055,
                greaterThan(c, vec3(0.0031308)));
        color = vec4(c, 1.0);
    }
}"#;

pub(super) enum Output {
    Sdr = 0,
    ToneMap = 1,
    ScRgb = 2,
}

pub(super) struct Hdr {
    pub peak: u16,
    program: glow::Program,
    vao: glow::VertexArray,
    mode: glow::UniformLocation,
    picture: Target,
}

impl Hdr {
    pub fn new(ctx: &Context, peak: u16) -> Option<Self> {
        let gl = &ctx.gl;
        let picture = Target::create(ctx, [16, 16], glow::RGBA16F, None)?;
        // SAFETY: GL 4.2 is current, the sources are immutable and every
        // handle belongs to it. An init failure drops this entire context.
        unsafe {
            let program = gl.create_program().ok()?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, VERTEX),
                (glow::FRAGMENT_SHADER, FRAGMENT),
            ] {
                let shader = gl.create_shader(kind).ok()?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return None;
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return None;
            }
            let vao = gl.create_vertex_array().ok()?;
            let mode = gl.get_uniform_location(program, "output_mode")?;
            let scale = gl.get_uniform_location(program, "peak")?;
            gl.use_program(Some(program));
            gl.uniform_1_f32(Some(&scale), f32::from(peak) / 203.);
            gl.use_program(None);
            Some(Self {
                peak,
                program,
                vao,
                mode,
                picture,
            })
        }
    }

    pub fn framebuffer(&mut self, ctx: &Context, size: [u32; 2]) -> Option<glow::Framebuffer> {
        if self.picture.size != size {
            let picture = Target::create(ctx, size, glow::RGBA16F, None)?;
            std::mem::replace(&mut self.picture, picture).release(&ctx.gl);
        }
        Some(self.picture.fbo)
    }

    pub fn write(&self, gl: &glow::Context, target: &Target, mode: Output) {
        let [w, h] = self.picture.size;
        debug_assert_eq!(target.size, self.picture.size);
        // SAFETY: The current GL context owns the program, array and both
        // complete framebuffers. Sampling uses integer texels in bounds.
        // Restore the default bindings expected by libmpv on the next frame.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.fbo));
            gl.viewport(0, 0, w as i32, h as i32);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.use_program(Some(self.program));
            gl.uniform_1_i32(Some(&self.mode), mode as i32);
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.picture.texture));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    pub fn release(self, gl: &glow::Context) {
        self.picture.release(gl);
        // SAFETY: called exactly once, before dropping the GL context.
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
    }
}
