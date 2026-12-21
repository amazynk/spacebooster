//! The effects layer (the Arcade design, `prototype/arcade.html`): confetti and slowly turning
//! rays behind the results after a clean.
//!
//! What moves where is plain Rust ([`Burst::pieces`]), so it can be tested without a GPU. On
//! the wgpu renderer [`Gpu`] draws the pieces into a texture of their own on Slint's device,
//! which the window shows as an image over the results. On the software renderer the window
//! draws the confetti itself from the same pieces, without the rays.

use std::f32::consts::{PI, TAU};

use slint::wgpu_30::wgpu;

/// The confetti's colours: gold, green, mint, rose, peach and white.
const COLORS: [[f32; 3]; 6] = [
    [1.0, 0.769, 0.180],
    [0.455, 0.902, 0.333],
    [0.549, 0.961, 0.847],
    [1.0, 0.478, 0.675],
    [1.0, 0.502, 0.408],
    [1.0, 1.0, 1.0],
];

/// How many pieces of confetti.
const COUNT: usize = 90;
/// The rays turn once every 26 s, and the effects stop after this long (an idle window draws
/// nothing, so the rays don't turn for ever).
const RAYS_TURN: f32 = 26.0;
pub const LENGTH: f32 = 4.0;

/// What a piece is drawn as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A rounded strip of paper.
    Strip,
    /// A round dot.
    Dot,
    /// The rays: a disc of gold wedges that fades towards its edge.
    Rays,
}

/// One thing to draw: centre and size in logical pixels, turn in radians, colour (0 to 1) and
/// opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub turn: f32,
    pub color: [f32; 3],
    pub alpha: f32,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy)]
struct Paper {
    /// Where it starts across the window, 0 to 1.
    across: f32,
    /// How far it drifts sideways, and how far it turns, over its fall.
    drift: f32,
    spin: f32,
    /// How long it falls, and when it starts.
    fall: f32,
    delay: f32,
    color: usize,
    dot: bool,
}

/// One burst of confetti and the rays, for a window `w` × `h` logical pixels, with the rays
/// centred at `rays`.
#[derive(Debug, Clone)]
pub struct Burst {
    papers: Vec<Paper>,
    w: f32,
    h: f32,
    rays: Option<(f32, f32)>,
}

/// A small, fixed random sequence (xorshift), so a burst is the same every time.
struct Rng(u32);

impl Rng {
    #[expect(clippy::cast_precision_loss, reason = "a fraction")]
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
}

/// CSS's `cubic-bezier(.3, .6, .5, 1)`, near enough: quick at first, settling at the end.
fn ease(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powf(2.2)
}

impl Burst {
    pub fn new(w: f32, h: f32, rays: Option<(f32, f32)>) -> Self {
        let mut rng = Rng(0x2545_F491);
        let papers = (0..COUNT)
            .map(|i| Paper {
                across: rng.next(),
                drift: (rng.next() - 0.5) * 260.0,
                spin: (rng.next() - 0.5) * 900.0_f32.to_radians(),
                fall: 1.6 + rng.next() * 1.6,
                delay: rng.next() * 0.5,
                color: i % COLORS.len(),
                dot: i % 3 == 0,
            })
            .collect();
        Self { papers, w, h, rays }
    }

    /// Whether everything has fallen and faded by `t` seconds.
    pub fn done(&self, t: f32) -> bool {
        t >= LENGTH
    }

    /// What to draw `t` seconds in: the rays first (behind), then each piece still falling.
    pub fn pieces(&self, secs: f32) -> Vec<Piece> {
        let mut out = Vec::with_capacity(COUNT + 1);
        if let Some((x, y)) = self.rays {
            // Fade in over half a second, out over the last one.
            let alpha = (secs * 2.0).min(1.0) * (LENGTH - secs).clamp(0.0, 1.0);
            if alpha > 0.0 {
                out.push(Piece {
                    x,
                    y,
                    w: 900.0,
                    h: 900.0,
                    turn: secs / RAYS_TURN * TAU,
                    color: COLORS[0],
                    alpha: alpha * 0.55,
                    kind: Kind::Rays,
                });
            }
        }
        for p in &self.papers {
            let along = (secs - p.delay) / p.fall;
            if !(0.0..1.0).contains(&along) {
                continue;
            }
            let e = ease(along);
            let (w, h) = if p.dot { (8.0, 8.0) } else { (8.0, 13.0) };
            out.push(Piece {
                x: p.across * self.w + p.drift * e,
                y: -12.0 + (self.h * 1.05 + 12.0) * e,
                w,
                h,
                turn: p.spin * e,
                color: COLORS[p.color],
                alpha: 1.0 - along,
                kind: if p.dot { Kind::Dot } else { Kind::Strip },
            });
        }
        out
    }
}

const SHADER: &str = r"
struct Screen { size: vec2<f32>, scale: f32, pad: f32 };
@group(0) @binding(0) var<uniform> screen: Screen;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) half: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) kind: f32,
};

@vertex
fn vs(
    @builtin(vertex_index) vi: u32,
    @location(0) center: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) turn: f32,
    @location(3) kind: f32,
    @location(4) color: vec4<f32>,
) -> Out {
    var corners = array<vec2<f32>, 6>(
        vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
        vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0),
    );
    let half = size * 0.5 * screen.scale;
    let p = corners[vi] * half;
    let c = cos(turn);
    let s = sin(turn);
    let at = vec2(p.x * c - p.y * s, p.x * s + p.y * c) + center * screen.scale;
    var o: Out;
    o.pos = vec4(at.x / screen.size.x * 2.0 - 1.0, 1.0 - at.y / screen.size.y * 2.0, 0.0, 1.0);
    o.local = p;
    o.half = half;
    o.color = color;
    o.kind = kind;
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    var a = i.color.a;
    if i.kind < 0.5 {
        // A strip with rounded corners.
        let r = 2.0 * screen.scale;
        let q = abs(i.local) - i.half + vec2(r);
        let d = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
        a = a * clamp(0.5 - d, 0.0, 1.0);
    } else if i.kind < 1.5 {
        let d = length(i.local) - i.half.x;
        a = a * clamp(0.5 - d, 0.0, 1.0);
    } else {
        // Rays: 20 gold wedges, solid near the middle and gone by three quarters out.
        let r = length(i.local) / i.half.x;
        let k = fract(atan2(i.local.y, i.local.x) / radians(18.0));
        let wedge = smoothstep(0.0, 0.05, k) * (1.0 - smoothstep(0.45, 0.5, k));
        a = a * wedge * (1.0 - smoothstep(0.3, 0.75, r)) * 0.3;
    }
    // Slint reads the texture as straight (not premultiplied) alpha.
    if a < 0.01 {
        discard;
    }
    return vec4(i.color.rgb, a);
}
";

/// The floats per piece: centre, size, turn, kind, colour with opacity.
const FLOATS: usize = 10;
const STRIDE: u64 = (FLOATS * 4) as u64;
const MAX_PIECES: u64 = 128;

/// Draws pieces into textures of their own, on Slint's device. Two textures take turns, so each
/// frame is a new image and the window redraws.
#[derive(Debug)]
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    screen: wgpu::Buffer,
    bind: wgpu::BindGroup,
    pieces: wgpu::Buffer,
    targets: [Option<wgpu::Texture>; 2],
    turn: usize,
}

impl Gpu {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fx"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let screen = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fx"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Float32, 4 => Float32x4
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fx"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: STRIDE,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    // Straight alpha: the colour of the piece on top, the coverage of all.
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent::REPLACE,
                        alpha: wgpu::BlendComponent::OVER,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let pieces = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx pieces"),
            size: STRIDE * MAX_PIECES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { device, queue, pipeline, screen, bind, pieces, targets: [None, None], turn: 0 }
    }

    /// Draw `pieces` (in logical pixels) on a clear texture `width` × `height` physical pixels.
    pub fn draw(&mut self, pieces: &[Piece], width: u32, height: u32, scale: f32) -> wgpu::Texture {
        self.turn = (self.turn + 1) % 2;
        let target = match &self.targets[self.turn] {
            Some(t) if t.width() == width && t.height() == height => t.clone(),
            _ => {
                let t = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("fx"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                self.targets[self.turn] = Some(t.clone());
                t
            }
        };
        #[expect(clippy::cast_precision_loss, reason = "a window's size")]
        let screen = [width as f32, height as f32, scale, 0.0];
        self.queue.write_buffer(&self.screen, 0, &floats(&screen));
        let shown: Vec<&Piece> = pieces.iter().take(usize::try_from(MAX_PIECES).unwrap_or(0)).collect();
        let mut data = Vec::with_capacity(shown.len() * FLOATS);
        for p in &shown {
            let kind = match p.kind {
                Kind::Strip => 0.0,
                Kind::Dot => 1.0,
                Kind::Rays => 2.0,
            };
            data.extend_from_slice(&[
                p.x, p.y, p.w, p.h, p.turn, kind, p.color[0], p.color[1], p.color[2], p.alpha,
            ]);
        }
        if !data.is_empty() {
            self.queue.write_buffer(&self.pieces, 0, &floats(&data));
        }
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("fx") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fx"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
            if !shown.is_empty() {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind, &[]);
                pass.set_vertex_buffer(0, self.pieces.slice(..));
                pass.draw(0..6, 0..u32::try_from(shown.len()).unwrap_or(0));
            }
        }
        self.queue.submit([encoder.finish()]);
        target
    }
}

fn floats(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// A piece's turn in degrees, for the software fallback's rectangles.
pub fn degrees(turn: f32) -> f32 {
    turn * 180.0 / PI
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confetti_falls_down_the_window_and_fades() {
        let b = Burst::new(1180.0, 780.0, None);
        assert!(b.pieces(0.0).len() < COUNT, "some wait their turn");
        let mid = b.pieces(1.0);
        assert!(mid.len() > COUNT / 2);
        assert!(mid.iter().all(|p| p.y > -13.0 && p.alpha > 0.0 && p.alpha <= 1.0));
        let later = b.pieces(2.0);
        let avg = |v: &[Piece]| {
            v.iter().map(|p| p.y).sum::<f32>() / f32::from(u16::try_from(v.len().max(1)).unwrap_or(1))
        };
        assert!(avg(&later) > avg(&mid), "it falls");
        assert!(b.pieces(LENGTH).is_empty(), "all gone by the end");
        assert!(b.done(LENGTH) && !b.done(1.0));
    }

    #[test]
    fn the_rays_turn_and_fade() {
        let b = Burst::new(1180.0, 780.0, Some((590.0, 200.0)));
        let ray = |t| b.pieces(t).into_iter().find(|p| p.kind == Kind::Rays);
        assert!(ray(0.0).is_none(), "they fade in");
        let (a, c) = (ray(1.0).unwrap(), ray(2.0).unwrap());
        assert!(c.turn > a.turn);
        assert!(ray(LENGTH).is_none(), "and out");
    }

    #[test]
    fn a_burst_is_the_same_every_time() {
        let a = Burst::new(800.0, 600.0, None).pieces(1.2);
        let b = Burst::new(800.0, 600.0, None).pieces(1.2);
        assert_eq!(a, b);
    }

    /// Draws a frame on this machine's GPU and reads it back: run by hand
    /// (`cargo test -p spacebooster-ui fx -- --ignored`).
    #[test]
    #[ignore = "needs a GPU"]
    fn draws_on_this_machines_gpu() {
        let (device, queue) = crate::gpu::test_device().expect("a GPU device");
        let mut gpu = Gpu::new(device.clone(), queue.clone());
        let burst = Burst::new(384.0, 300.0, Some((192.0, 120.0)));
        let texture = gpu.draw(&burst.pieces(1.0), 384, 300, 1.0);
        // Rows are copied in multiples of 256 bytes: 384 px × 4.
        let row = 384 * 4;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * 300),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
        let bytes = buffer.slice(..).get_mapped_range().expect("mapped").to_vec();
        let lit = bytes.chunks(4).filter(|px| px[3] > 0).count();
        assert!(lit > 1000, "only {lit} pixels drawn");
        assert!(lit < 384 * 300, "the background stays clear");
    }
}
