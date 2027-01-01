// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Draws scenes with the graphics card.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::el::{Frame, Picture};
use crate::paint::{Scene, Shape, Source, Sprite, kind};
use crate::svg::Svgs;
use crate::text::Text;

/// How wide the textures for letters and icons and for what has colors are at first, and how wide they may get.
const LETTERS: u32 = 1024;
const COLORS: u32 = 512;
const MOST: u32 = 2048;
/// What isn't drawn any more goes after so many frames, or after a while if there are hardly any.
const UNUSED: u32 = 240;
const STALE: Duration = Duration::from_secs(20);

/// Drawings packed into one texture, row by row.
struct Atlas {
    texture: wgpu::Texture,
    x: u32,
    y: u32,
    row: u32,
    /// How much of the upper left corner was the whole texture before it grew. The rows begin beside that, then below it.
    old: u32,
    bytes: u32,
}

impl Atlas {
    fn new(device: &wgpu::Device, side: u32, format: wgpu::TextureFormat, bytes: u32) -> Self {
        let usage = wgpu::TextureUsages::COPY_SRC;
        Self { texture: texture_for(device, side, side, format, usage), x: 1, y: 1, row: 0, old: 0, bytes }
    }

    fn side(&self) -> u32 {
        self.texture.width()
    }

    /// Finds room for a drawing of this size.
    fn room(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let side = self.side();
        if self.x + w + 1 > side {
            self.x = self.old + 1;
            self.y += self.row + 1;
            self.row = 0;
        }
        if self.old > 0 && (self.y + h + 1 > self.old || self.x + w + 1 > side) {
            (self.x, self.y, self.row) = (1, self.old + 1, 0);
            self.old = 0;
        }
        if self.y + h + 1 > side || self.x + w + 1 > side {
            return None;
        }
        let at = (self.x, self.y);
        self.x += w + 1;
        self.row = self.row.max(h);
        Some(at)
    }

    fn put(&mut self, queue: &wgpu::Queue, w: u32, h: u32, data: &[u8]) -> Option<(u32, u32)> {
        let at = self.room(w, h)?;
        write(queue, &self.texture, at, (w, h), data, w * self.bytes);
        Some(at)
    }

    /// Gets twice as wide and high, and everything stays where it is. Says no if it is as large as it may be.
    fn grow(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let old = self.side();
        if old >= MOST {
            return false;
        }
        let was = std::mem::replace(self, Self::new(device, old * 2, self.texture.format(), self.bytes)).texture;
        self.old = old;
        self.x = old + 1;
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(was.as_image_copy(), self.texture.as_image_copy(), was.size());
        queue.submit([encoder.finish()]);
        true
    }

    fn clear(&mut self) {
        (self.x, self.y, self.row, self.old) = (1, 1, 0, 0);
    }
}

fn texture(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
    texture_for(device, w, h, format, wgpu::TextureUsages::empty())
}

fn texture_for(
    device: &wgpu::Device,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
    more: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | more,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn write(queue: &wgpu::Queue, to: &wgpu::Texture, at: (u32, u32), size: (u32, u32), data: &[u8], stride: u32) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: to,
            mip_level: 0,
            origin: wgpu::Origin3d { x: at.0, y: at.1, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
        wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
}

#[derive(Clone, Copy)]
struct Slot {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    color: bool,
}

/// There is no room in one of the atlases.
struct Full {
    color: bool,
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum Key {
    /// The picture, and how often it was made half as large.
    Pixels(u64, u32),
    Svg(std::sync::Arc<str>, u32, u32),
    Video(usize),
}

struct Held {
    group: wgpu::BindGroup,
    planes: Vec<wgpu::Texture>,
    serial: u64,
    used: u32,
    seen: Instant,
}

/// The graphics card, shared by all windows.
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    base_layout: wgpu::BindGroupLayout,
    planes_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    masks: Atlas,
    colors: Atlas,
    slots: HashMap<Sprite, Option<Slot>>,
    pictures: HashMap<Key, Held>,
    blank: wgpu::BindGroup,
    svgs: Svgs,
    frame: u32,
    swept: Instant,
    lost: Arc<AtomicBool>,
}

fn plane(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// How often a picture is made half as large before the graphics card makes it fit. A card only looks at four pixels at a
/// time, so a large picture drawn small would lose most of what is in it.
fn halves(from: (u32, u32), to: (u32, u32)) -> u32 {
    let by = (from.0 / to.0.max(1)).min(from.1 / to.1.max(1));
    by.max(1).ilog2()
}

fn halve(d: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (tw, th) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = Vec::with_capacity((tw * th * 4) as usize);
    let at = |x: u32, y: u32, c: usize| u32::from(d[((y.min(h - 1) * w + x.min(w - 1)) * 4) as usize + c]);
    for y in 0..th {
        for x in 0..tw {
            for c in 0..4 {
                let (x, y) = (x * 2, y * 2);
                out.push(((at(x, y, c) + at(x + 1, y, c) + at(x, y + 1, c) + at(x + 1, y + 1, c) + 2) / 4) as u8);
            }
        }
    }
    (out, tw, th)
}

/// Multiplies colors with their alpha.
pub fn multiply(d: &mut [u8]) {
    for p in d.as_chunks_mut::<4>().0.iter_mut().filter(|p| p[3] != 255) {
        for i in 0..3 {
            p[i] = (u16::from(p[i]) * u16::from(p[3]) / 255) as u8;
        }
    }
}

/// The pixels of a picture that is shown at about this size.
pub fn pixels(p: &Picture, [w, h]: [u32; 2], svgs: &mut Svgs) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, data) = match p {
        Picture::Pixels { width, height, data, .. } => {
            if data.len() < (*width as usize) * (*height as usize) * 4 {
                return None;
            }
            let mut d = data.to_vec();
            multiply(&mut d);
            let (mut sw, mut sh) = (*width, *height);
            for _ in 0..halves((sw, sh), (w, h)) {
                (d, sw, sh) = halve(&d, sw, sh);
            }
            (sw, sh, d)
        }
        Picture::Moving(_) => return None,
        Picture::Svg(s) => {
            let r = svgs.draw(s, w, h)?;
            (r.width, r.height, r.data)
        }
    };
    (data.len() >= (w * h * 4) as usize && w > 0 && h > 0).then_some((w, h, data))
}

impl Gpu {
    /// Opens the graphics card that can draw to the given window, or any if there is none.
    /// `plain` leaves the graphics card alone and lets the processor draw.
    pub fn open(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>, plain: bool) -> Result<Self, String> {
        let adapter = |fallback| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                // The interface is light work. The strong card is left to games.
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: fallback,
                compatible_surface: surface,
                ..Default::default()
            }))
        };
        let adapter =
            adapter(plain).or_else(|_| adapter(!plain)).map_err(|e| format!("no way to draw was found: {e}"))?;
        let about = adapter.get_info();
        log::info!("{} draws the windows with {} ({:?})", about.name, about.backend, about.device_type);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| format!("the graphics card could not be opened: {e}"))?;
        // The system resets a card that hangs, and it is gone when its driver is updated or it is unplugged.
        let lost = Arc::new(AtomicBool::new(false));
        let l = lost.clone();
        device.set_device_lost_callback(move |why, what| {
            if why != wgpu::DeviceLostReason::Destroyed {
                log::warn!("the graphics card was lost: {what}");
            }
            l.store(true, Ordering::Relaxed);
        });
        let l = lost.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            // Nothing works on a card that is gone, and it is opened anew before the next picture.
            if l.load(Ordering::Relaxed) {
                return;
            }
            log::error!("the graphics card reported an error: {e}");
            // Anything else is a mistake in how it is used. Tests are to find those.
            let fatal = !matches!(e, wgpu::Error::Validation { .. });
            debug_assert!(fatal, "{e}");
            l.fetch_or(fatal, Ordering::Relaxed);
        }));

        let base_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                plane(2),
                plane(3),
            ],
        });
        let planes_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[plane(0), plane(1), plane(2)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&base_layout), Some(&planes_layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(include_str!("shapes.wgsl").into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let masks = Atlas::new(&device, LETTERS, wgpu::TextureFormat::R8Unorm, 1);
        let colors = Atlas::new(&device, COLORS, wgpu::TextureFormat::Rgba8Unorm, 4);
        let none = texture(&device, 1, 1, wgpu::TextureFormat::R8Unorm);
        let blank = group(&device, &planes_layout, &[&none, &none, &none]);
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            pipelines: HashMap::new(),
            module,
            layout,
            base_layout,
            planes_layout,
            sampler,
            masks,
            colors,
            slots: HashMap::new(),
            pictures: HashMap::new(),
            blank,
            svgs: Svgs::default(),
            frame: 0,
            swept: Instant::now(),
            lost,
        })
    }

    /// Opens a graphics card before there is a window, with everything that the first picture needs. Whether it can draw
    /// to the window shows later.
    pub fn ahead(instance: wgpu::Instance) -> Result<Self, String> {
        let mut gpu = Self::open(instance, None, false)?;
        // Nearly every window has this one, and it would be made with the first picture otherwise.
        gpu.pipeline(wgpu::TextureFormat::Bgra8Unorm);
        Ok(gpu)
    }

    /// Whether it doesn't draw anything any more. Everything has to be opened anew then.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Whether there is a graphics card that could draw.
    pub fn is_there(instance: &wgpu::Instance) -> bool {
        let wish =
            wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::LowPower, ..Default::default() };
        pollster::block_on(instance.request_adapter(&wish))
            .is_ok_and(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
    }

    /// Whether the processor does the drawing.
    pub fn is_weak(&self) -> bool {
        self.adapter.get_info().device_type == wgpu::DeviceType::Cpu
    }

    fn pipeline(&mut self, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        const LAYOUT: [wgpu::VertexAttribute; 13] = wgpu::vertex_attr_array![
            0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4,
            7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x2, 11 => Uint32, 12 => Float32
        ];
        self.pipelines.entry(format).or_insert_with(|| {
            self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("place"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Shape>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &LAYOUT,
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some("fill"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    fn slot(&mut self, sprite: &Sprite, text: &mut Text) -> Result<Option<Slot>, Full> {
        if let Some(s) = self.slots.get(sprite) {
            return Ok(*s);
        }
        let made = match sprite {
            Sprite::Glyph(key) => {
                text.bitmap(*key).map(|b| (b.width, b.height, b.left as f32, -b.top as f32, b.color, b.data))
            }
            Sprite::Icon(src, w, h) => self.svgs.draw(src, *w, *h).map(|r| {
                let alpha = r.data.chunks_exact(4).map(|p| p[3]).collect();
                (r.width, r.height, 0.0, 0.0, false, alpha)
            }),
        };
        let Some((w, h, left, top, color, mut data)) = made else {
            self.slots.insert(sprite.clone(), None);
            return Ok(None);
        };
        let atlas = if color { &mut self.colors } else { &mut self.masks };
        if color {
            multiply(&mut data);
        }
        let Some((x, y)) = atlas.put(&self.queue, w, h, &data) else { return Err(Full { color }) };
        let slot = Slot { x: x as f32, y: y as f32, w: w as f32, h: h as f32, left, top, color };
        self.slots.insert(sprite.clone(), Some(slot));
        Ok(Some(slot))
    }

    /// Finds or draws every letter and icon a scene uses. An atlas that is full grows, and starts over once it can't.
    fn sprites(&mut self, scene: &mut Scene, text: &mut Text) {
        let mut over = false;
        'again: loop {
            for (at, sprite) in &scene.sprites {
                let slot = match self.slot(sprite, text) {
                    Ok(s) => s,
                    Err(Full { color }) => {
                        let atlas = if color { &mut self.colors } else { &mut self.masks };
                        if !atlas.grow(&self.device, &self.queue) {
                            if std::mem::replace(&mut over, true) {
                                continue;
                            }
                            self.slots.clear();
                            self.masks.clear();
                            self.colors.clear();
                        }
                        // Where in the texture the others are has changed with its size.
                        continue 'again;
                    }
                };
                let s = &mut scene.shapes[*at as usize];
                let Some(slot) = slot else {
                    s.opacity = 0.0;
                    continue;
                };
                if matches!(sprite, Sprite::Glyph(_)) && s.rect[2] == 0.0 {
                    s.rect = [s.rect[0] + slot.left, s.rect[1] + slot.top, slot.w, slot.h];
                }
                let k = if slot.color { self.colors.side() } else { self.masks.side() } as f32;
                s.uv = [slot.x / k, slot.y / k, slot.w / k, slot.h / k];
                s.kind = if slot.color { kind::COLOR } else { kind::MASK };
            }
            return;
        }
    }

    fn picture(&mut self, source: &Source) -> Option<Key> {
        let key = match source {
            Source::Atlas => return None,
            Source::Picture(Picture::Pixels { id, width, height, .. }, [w, h]) => {
                Key::Pixels(*id, halves((*width, *height), (*w, *h)))
            }
            Source::Picture(Picture::Svg(s), [w, h]) => Key::Svg(s.clone(), *w, *h),
            Source::Picture(Picture::Moving(_), _) => return None,
            Source::Video(v) => Key::Video(Arc::as_ptr(v).cast::<()>() as usize),
        };
        let frame = self.frame;
        match source {
            Source::Atlas => {}
            Source::Picture(p, [w, h]) => {
                if let Some(held) = self.pictures.get_mut(&key) {
                    (held.used, held.seen) = (frame, Instant::now());
                    return Some(key);
                }
                let (w, h, data) = pixels(p, [*w, *h], &mut self.svgs)?;
                let t = texture(&self.device, w, h, wgpu::TextureFormat::Rgba8Unorm);
                write(&self.queue, &t, (0, 0), (w, h), &data, w * 4);
                let group = group(&self.device, &self.planes_layout, &[&t, &t, &t]);
                self.pictures
                    .insert(key.clone(), Held { group, planes: vec![t], serial: 0, used: frame, seen: Instant::now() });
            }
            Source::Video(v) => {
                let serial = v.serial();
                if let Some(held) = self.pictures.get_mut(&key)
                    && held.serial == serial
                {
                    (held.used, held.seen) = (frame, Instant::now());
                    return Some(key);
                }
                let f = v.frame()?;
                self.video(key.clone(), &f, serial);
            }
        }
        Some(key)
    }

    fn video(&mut self, key: Key, f: &Frame, serial: u64) {
        let half = (f.width.div_ceil(2), f.height.div_ceil(2));
        let sizes = [(f.width, f.height), half, half];
        let fits = self
            .pictures
            .get(&key)
            .is_some_and(|h| h.planes.len() == 3 && h.planes[0].width() == f.width && h.planes[0].height() == f.height);
        if !fits {
            let planes: Vec<_> =
                sizes.iter().map(|(w, h)| texture(&self.device, *w, *h, wgpu::TextureFormat::R8Unorm)).collect();
            let group = group(&self.device, &self.planes_layout, &[&planes[0], &planes[1], &planes[2]]);
            self.pictures.insert(key.clone(), Held { group, planes, serial, used: self.frame, seen: Instant::now() });
        }
        let Some(held) = self.pictures.get_mut(&key) else { return };
        held.serial = serial;
        (held.used, held.seen) = (self.frame, Instant::now());
        for i in 0..3 {
            let (w, h) = sizes[i];
            if f.planes[i].len() >= (f.strides[i] * (h - 1) + w) as usize {
                write(&self.queue, &held.planes[i], (0, 0), (w, h), &f.planes[i], f.strides[i]);
            }
        }
    }

    /// A buffer with this in it. There is none if the card is lost at this moment or has no memory left, and everything has
    /// to be opened anew then. What wgpu has for this stops the whole program instead.
    fn filled(&self, usage: wgpu::BufferUsages, with: &[u8]) -> Option<wgpu::Buffer> {
        let size = (with.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let b =
            self.device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: true });
        let filled = b.get_mapped_range_mut(..).map(|mut to| to.slice(..with.len()).copy_from_slice(with));
        if filled.is_err() {
            self.lost.store(true, Ordering::Relaxed);
            return None;
        }
        b.unmap();
        Some(b)
    }

    /// Draws a scene onto a texture. Says whether it did, which it can't once the card is lost.
    pub fn draw(&mut self, scene: &mut Scene, text: &mut Text, to: &wgpu::Texture, back: crate::Color) -> bool {
        self.frame += 1;
        self.sprites(scene, text);
        let sources: Vec<Source> = scene.batches.iter().map(|b| b.source.clone()).collect();
        let keys: Vec<Option<Key>> = sources.iter().map(|s| self.picture(s)).collect();
        let plain = to.format().remove_srgb_suffix();
        let view = to.create_view(&wgpu::TextureViewDescriptor { format: Some(plain), ..Default::default() });
        let size = [to.width() as f32, to.height() as f32, 0.0, 0.0];
        let Some(screen) = self.filled(wgpu::BufferUsages::UNIFORM, bytemuck::bytes_of(&size)) else { return false };
        let atlases = [&self.masks, &self.colors].map(|a| a.texture.create_view(&Default::default()));
        let base = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.base_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&atlases[0]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&atlases[1]) },
            ],
        });
        let empty = [Shape::default()];
        let shapes: &[Shape] = if scene.shapes.is_empty() { &empty } else { &scene.shapes };
        let Some(buffer) = self.filled(wgpu::BufferUsages::VERTEX, bytemuck::cast_slice(shapes)) else { return false };
        self.pipeline(plain);
        let pipeline = &self.pipelines[&plain];
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let clear = wgpu::Color {
                r: f64::from(back.r * back.a),
                g: f64::from(back.g * back.a),
                b: f64::from(back.b * back.a),
                a: f64::from(back.a),
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &base, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            for (batch, key) in scene.batches.iter().zip(&keys) {
                let group = match key {
                    Some(k) => match self.pictures.get(k) {
                        Some(h) => &h.group,
                        None => continue,
                    },
                    None if matches!(batch.source, Source::Atlas) => &self.blank,
                    None => continue,
                };
                pass.set_bind_group(1, group, &[]);
                pass.draw(0..4, batch.from..batch.to);
            }
        }
        // Before it goes off, as that is when wgpu really gives back what was let go.
        let now = self.frame;
        if now.is_multiple_of(60) || self.swept.elapsed() >= STALE {
            self.swept = Instant::now();
            self.pictures.retain(|_, h| h.used == now || h.used + UNUSED > now && h.seen.elapsed() < STALE);
        }
        self.queue.submit([encoder.finish()]);
        !self.is_lost()
    }

    /// Lets go of all pictures. They come back by themselves once they are drawn again.
    pub fn drop_pictures(&mut self) {
        self.pictures.clear();
        // Nothing is drawn any more that would give them back.
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Draws a scene to a picture in memory.
    pub fn snapshot(
        &mut self,
        scene: &mut Scene,
        text: &mut Text,
        w: u32,
        h: u32,
        back: crate::Color,
    ) -> image::RgbaImage {
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        if !self.draw(scene, text, &target, back) {
            return image::RgbaImage::new(w, h);
        }
        let stride = (w * 4).next_multiple_of(256);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let mut out = image::RgbaImage::new(w, h);
        if let Ok(data) = buffer.slice(..).get_mapped_range() {
            for (y, row) in data.chunks(stride as usize).enumerate().take(h as usize) {
                let from = y * (w * 4) as usize;
                out.as_flat_samples_mut().samples[from..from + (w * 4) as usize]
                    .copy_from_slice(&row[..(w * 4) as usize]);
            }
        }
        out
    }
}

fn group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, planes: &[&wgpu::Texture; 3]) -> wgpu::BindGroup {
    let views = planes.map(|t| t.create_view(&Default::default()));
    let entries: Vec<_> = views
        .iter()
        .enumerate()
        .map(|(i, v)| wgpu::BindGroupEntry { binding: i as u32, resource: wgpu::BindingResource::TextureView(v) })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Color;

    /// A computer without any way to draw has nothing to lose.
    #[test]
    fn a_lost_card_is_noticed() {
        let Ok(mut gpu) = crate::stage::gpu() else { return };
        let mut text = Text::new(true);
        let (mut one, mut other) = (Scene::new(1.0), Scene::new(1.0));
        gpu.snapshot(&mut one, &mut text, 8, 8, Color::CLEAR);
        assert!(!gpu.is_lost());
        gpu.device.destroy();
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        assert!(gpu.is_lost());
        // Whatever is opened after it has nothing to do with it.
        let mut new = crate::stage::gpu().unwrap();
        assert!(!new.is_lost());
        new.snapshot(&mut other, &mut text, 8, 8, Color::CLEAR);
    }

    /// Whatever was drawn before an atlas grew looks the same after it, and so does what comes in then.
    #[test]
    fn an_atlas_grows() {
        let Ok(mut gpu) = crate::stage::gpu() else { return };
        let mut text = Text::new(false);
        let face = crate::text::Face {
            family: crate::style::Family::Sans,
            size: 14.0,
            weight: 400,
            italic: false,
            line: 20.0,
            spacing: 0.0,
            tabular: false,
            color: Color::BLACK,
            underline: false,
            strike: false,
        };
        let words = "Bring soup for the winter map";
        let run = crate::text::Run { text: words.into(), face, node: 0, space: None };
        let line = text.layout(&[run], crate::text::Fit::default());
        let mut draw = |gpu: &mut Gpu, scale: f32| {
            let mut scene = Scene::new(scale);
            let all = crate::geom::Rect::new(0.0, 0.0, 1000.0, 100.0);
            let clip = crate::paint::Clip { rect: all, radii: [0.0; 4], fade: Default::default(), edge: (0.0, 0.0) };
            let mut p = crate::paint::Painter {
                scene: &mut scene,
                text: &mut text,
                frame: crate::paint::Frame { clip, opacity: 1.0, turn: None },
                rect: all,
                color: Color::BLACK,
                now: 0.0,
                holes: vec![],
            };
            for g in &line.lines[0].glyphs {
                p.glyph(g, 0.0, 20.0, Color::BLACK);
            }
            gpu.snapshot(&mut scene, &mut text, 200, 30, Color::WHITE)
        };
        let before = draw(&mut gpu, 1.0);
        assert!(before.pixels().any(|p| p.0[0] < 100), "there is something to see");
        assert_eq!(gpu.masks.side(), LETTERS);
        let mut size = 4.0;
        while gpu.masks.side() < MOST {
            size += 1.0;
            draw(&mut gpu, size);
        }
        let known = gpu.slots.len();
        assert!(draw(&mut gpu, 1.0) == before);
        assert_eq!(gpu.slots.len(), known, "nothing was drawn anew");
        // It is full in the end, and starts over. The letters are at other places in it then, which some cards that are
        // only software round a little differently.
        while gpu.slots.len() >= known {
            size += 1.0;
            draw(&mut gpu, size);
        }
        let after = draw(&mut gpu, 1.0);
        let off = after.as_raw().iter().zip(before.as_raw()).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off <= Some(2), "off by up to {off:?}");
    }

    /// A driver is updated just while something is drawn. That picture is missing, and everything goes on.
    #[test]
    fn a_card_that_is_lost_while_it_draws_does_no_harm() {
        let Ok(mut gpu) = crate::stage::gpu() else { return };
        let mut text = Text::new(true);
        let mut scene = Scene::new(1.0);
        gpu.snapshot(&mut scene, &mut text, 8, 8, Color::WHITE);
        gpu.device.destroy();
        let to = gpu.snapshot(&mut scene, &mut text, 8, 8, Color::WHITE);
        assert_eq!(to.get_pixel(4, 4).0, [0; 4]);
        assert!(gpu.is_lost());
    }

    /// Says where the mistake is, which the graphics layer doesn't.
    #[test]
    fn the_shaders_are_right() {
        let source = include_str!("shapes.wgsl");
        let module =
            wgpu::naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        let mut check = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        check.validate(&module).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    }
}
