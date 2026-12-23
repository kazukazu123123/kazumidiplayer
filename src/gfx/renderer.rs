//! The window surface, and turning a recorded [`Canvas`] into GPU work.

use std::sync::Arc;

use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use super::canvas::{Canvas, Command, Effect, Params, Step, Target, Vertex};
use super::texture::TEXTURE_FORMAT;
use super::{Color, Gfx};

/// Samples per pixel on the screen, for the tilted Flip 3D cards and the
/// round toggles.
const SCREEN_SAMPLES: u32 = 4;

/// What happened to a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Presented,
    /// The window has no image to draw to right now, e.g. because it is
    /// covered or was just resized. Presenting did not pace the caller.
    Skipped,
}

pub struct Renderer {
    gfx: Gfx,
    /// The window image for the next frame, see [`Renderer::render`].
    next_image: Option<wgpu::SurfaceTexture>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Format the surface is drawn as. Never sRGB, see [`TEXTURE_FORMAT`].
    screen_format: wgpu::TextureFormat,
    multisampled: Option<wgpu::TextureView>,
    vsync: bool,
    /// How to present when VSync follows the desktop compositor instead of the
    /// monitor, see [`compositor_present_mode`].
    compositor_mode: Option<wgpu::PresentMode>,
    needs_configure: bool,

    pipelines: Pipelines,
    params_layout: wgpu::BindGroupLayout,
    vertices: GrowingBuffer,
    indices: GrowingBuffer,
    params: GrowingBuffer,
}

struct Pipelines {
    sprite: wgpu::RenderPipeline,
    screen_sprite: wgpu::RenderPipeline,
    keyboard: wgpu::RenderPipeline,
    bend: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    mipmap: wgpu::RenderPipeline,
}

/// A buffer rewritten every frame, reallocated when the data outgrows it.
struct GrowingBuffer {
    label: &'static str,
    usage: wgpu::BufferUsages,
    buffer: Option<wgpu::Buffer>,
}

impl GrowingBuffer {
    fn new(label: &'static str, usage: wgpu::BufferUsages) -> Self {
        Self {
            label,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            buffer: None,
        }
    }

    /// Upload `data`. Returns `None` when there is none.
    fn write(&mut self, gfx: &Gfx, data: &[u8]) -> Option<&wgpu::Buffer> {
        if data.is_empty() {
            return None;
        }
        let size = data.len() as u64;
        if self.buffer.as_ref().is_none_or(|b| b.size() < size) {
            self.buffer = Some(gfx.device().create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: size.next_power_of_two().max(4096),
                usage: self.usage,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.buffer.as_ref()?;
        gfx.queue().write_buffer(buffer, 0, data);
        Some(buffer)
    }
}

impl Renderer {
    /// Set up the GPU for `window`, drawing at `size` pixels.
    pub fn new(
        window: Arc<Window>,
        display: OwnedDisplayHandle,
        size: (u32, u32),
        vsync: bool,
    ) -> Result<(Self, Canvas), String> {
        // WGPU_BACKEND and friends can override the choice of backend.
        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(display)),
        );
        let surface = instance
            .create_surface(window)
            .map_err(|e| format!("cannot draw to the window: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| format!("no usable graphics adapter: {e}"))?;
        let info = adapter.get_info();
        println!("[INFO] Graphics: {} ({})", info.name, info.backend);

        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            // The low baseline runs on every backend. Texture sizes follow the
            // adapter, so windows can span several monitors.
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(limits),
            ..Default::default()
        }))
        .map_err(|e| format!("cannot open the graphics device: {e}"))?;

        let capabilities = surface.get_capabilities(&adapter);
        let surface_format = capabilities
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .or_else(|| capabilities.formats.first().copied())
            .ok_or("the graphics adapter cannot present to the window")?;
        let screen_format = surface_format.remove_srgb_suffix();
        let alpha_mode = if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
        {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            wgpu::CompositeAlphaMode::Auto
        };
        let compositor_mode = compositor_present_mode(&capabilities);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.0,
            height: size.1,
            present_mode: present_mode(vsync, compositor_mode),
            // Every frame queued up is one more the picture lags the input by.
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: if screen_format == surface_format {
                Vec::new()
            } else {
                vec![screen_format]
            },
        };

        let gfx = Gfx::new(device, queue);
        let params_layout =
            gfx.device()
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("params"),
                    entries: &[wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: None,
                        },
                        count: None,
                    }],
                });
        let pipelines = Pipelines::new(&gfx, &params_layout, screen_format);
        let canvas = Canvas::new(gfx.clone());
        let renderer = Self {
            gfx,
            next_image: None,
            surface,
            config,
            screen_format,
            multisampled: None,
            vsync,
            compositor_mode,
            needs_configure: true,
            pipelines,
            params_layout,
            vertices: GrowingBuffer::new("vertices", wgpu::BufferUsages::VERTEX),
            indices: GrowingBuffer::new("indices", wgpu::BufferUsages::INDEX),
            params: GrowingBuffer::new("params", wgpu::BufferUsages::UNIFORM),
        };
        Ok((renderer, canvas))
    }

    /// Follow the window to a new size. A zero size (minimized) is ignored.
    pub fn resize(&mut self, width: u32, height: u32) {
        let max = self.gfx.max_texture_size();
        let (width, height) = (width.min(max), height.min(max));
        if width > 0 && height > 0 && (width, height) != self.size() {
            self.config.width = width;
            self.config.height = height;
            self.needs_configure = true;
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Whether presenting waits for the monitor. Applies to the next frame.
    pub fn set_vsync(&mut self, vsync: bool) {
        if self.vsync != vsync {
            self.vsync = vsync;
            self.config.present_mode = present_mode(vsync, self.compositor_mode);
            self.needs_configure = true;
        }
    }

    /// Start recording a frame for the current window size.
    pub fn begin_frame(&self, canvas: &mut Canvas) {
        canvas.reset(self.size());
    }

    fn acquire(&mut self) -> Option<wgpu::SurfaceTexture> {
        use wgpu::CurrentSurfaceTexture as Current;

        // A second try, for when the surface only turns out to be stale here.
        for _ in 0..2 {
            if std::mem::take(&mut self.needs_configure) {
                // The surface cannot change while one of its images is out.
                self.next_image = None;
                self.surface.configure(self.gfx.device(), &self.config);
                self.multisampled = None;
            }
            match self.surface.get_current_texture() {
                Current::Success(texture) => return Some(texture),
                Current::Suboptimal(texture) => {
                    self.needs_configure = true;
                    return Some(texture);
                }
                Current::Outdated | Current::Lost => self.needs_configure = true,
                Current::Timeout | Current::Occluded | Current::Validation => return None,
            }
        }
        None
    }

    /// Draw and present what `canvas` recorded, then wait until the window can
    /// take the next frame. Waiting here rather than before drawing lets the
    /// caller read its input after the wait, so the next frame shows it fresh.
    pub fn render(&mut self, canvas: &Canvas) -> RenderOutcome {
        let ready = if self.needs_configure {
            None
        } else {
            self.next_image.take()
        };
        let Some(surface_texture) = ready.or_else(|| self.acquire()) else {
            return RenderOutcome::Skipped;
        };
        let screen = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor {
                format: Some(self.screen_format),
                ..Default::default()
            });
        let device = self.gfx.device();
        let multisampled = self.multisampled.get_or_insert_with(|| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("multisampled screen"),
                size: surface_texture.texture.size(),
                mip_level_count: 1,
                sample_count: SCREEN_SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format: self.screen_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            texture.create_view(&Default::default())
        });

        let vertices = self
            .vertices
            .write(&self.gfx, bytemuck::cast_slice(&canvas.vertices));
        let indices = self
            .indices
            .write(&self.gfx, bytemuck::cast_slice(&canvas.indices));
        let params = self
            .params
            .write(&self.gfx, bytemuck::cast_slice(&canvas.params))
            .map(|buffer| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("params"),
                    layout: &self.params_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer,
                            offset: 0,
                            size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                        }),
                    }],
                })
            });

        let mut encoder = device.create_command_encoder(&Default::default());
        for step in &canvas.steps {
            let (target, clear, commands) = match step {
                Step::Pass {
                    target,
                    clear,
                    commands,
                } => (target, *clear, commands),
                Step::GenerateMipmaps(texture) => {
                    for (source, level) in self.gfx.mip_steps(texture) {
                        let mut pass = begin_pass(&mut encoder, &level, None, None);
                        pass.set_pipeline(&self.pipelines.mipmap);
                        pass.set_bind_group(0, &source, &[]);
                        pass.draw(0..3, 0..1);
                    }
                    continue;
                }
            };
            let (view, resolve) = match target {
                Target::Screen => (&*multisampled, Some(&screen)),
                Target::Texture(texture) => (texture.target_view(), None),
            };
            let mut pass = begin_pass(&mut encoder, view, resolve, clear);
            if let (Some(vertices), Some(indices)) = (vertices, indices) {
                pass.set_vertex_buffer(0, vertices.slice(..));
                pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                for command in commands {
                    self.pipelines
                        .draw(&mut pass, command, resolve.is_some(), params.as_ref());
                }
            }
        }
        self.gfx.queue().submit([encoder.finish()]);
        self.gfx.queue().present(surface_texture);
        if self.vsync && self.compositor_mode.is_some() {
            wait_for_compositor();
        }
        self.next_image = self.acquire();
        RenderOutcome::Presented
    }
}

/// The way to hand frames straight to the desktop compositor. On Windows, frames
/// queued for VSync still have to go through the compositor afterwards, which
/// took 45 ms from input to screen instead of 30 at 60 Hz. The compositor swaps
/// whole frames, so a window does not tear without the queue.
fn compositor_present_mode(
    capabilities: &wgpu::SurfaceCapabilities,
) -> Option<wgpu::PresentMode> {
    if !cfg!(windows) {
        return None;
    }
    [wgpu::PresentMode::Mailbox, wgpu::PresentMode::Immediate]
        .into_iter()
        .find(|mode| capabilities.present_modes.contains(mode))
}

fn present_mode(vsync: bool, compositor_mode: Option<wgpu::PresentMode>) -> wgpu::PresentMode {
    if vsync {
        compositor_mode.unwrap_or(wgpu::PresentMode::AutoVsync)
    } else {
        wgpu::PresentMode::AutoNoVsync
    }
}

/// Block until the desktop compositor has picked up what was presented.
fn wait_for_compositor() {
    #[cfg(windows)]
    {
        #[link(name = "dwmapi")]
        unsafe extern "system" {
            fn DwmFlush() -> i32;
        }
        // Safety: takes no arguments and only waits.
        if unsafe { DwmFlush() } < 0 {
            // Nothing waited, so do not spin.
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

fn begin_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    resolve_target: Option<&wgpu::TextureView>,
    clear: Option<Color>,
) -> wgpu::RenderPass<'a> {
    let load = match clear {
        Some(Color { r, g, b, a }) => wgpu::LoadOp::Clear(wgpu::Color {
            r: r as f64 / 255.0,
            g: g as f64 / 255.0,
            b: b as f64 / 255.0,
            a: a as f64 / 255.0,
        }),
        None => wgpu::LoadOp::Load,
    };
    // Only the resolved image is shown, the samples behind it can go.
    let store = if resolve_target.is_some() {
        wgpu::StoreOp::Discard
    } else {
        wgpu::StoreOp::Store
    };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load, store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

impl Pipelines {
    fn new(
        gfx: &Gfx,
        params_layout: &wgpu::BindGroupLayout,
        screen_format: wgpu::TextureFormat,
    ) -> Self {
        let device = gfx.device();
        let shader = device.create_shader_module(wgpu::include_wgsl!("shaders.wgsl"));
        let layout = |second: Option<&wgpu::BindGroupLayout>| {
            let groups = [Some(gfx.texture_layout()), second];
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &groups[..if second.is_some() { 2 } else { 1 }],
                immediate_size: 0,
            })
        };
        let plain = layout(None);
        let with_texture = layout(Some(gfx.texture_layout()));
        let with_params = layout(Some(params_layout));

        // Straight alpha. The alpha channel blends by the same factors as the
        // colors, which the translucent layers were tuned for.
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let vertex_attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Unorm8x4,
        ];
        let vertex_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &vertex_attributes,
        })];
        let pipeline = |label, layout, vertex, buffers, fragment, format, samples, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let quads = |label, layout, fragment, format, samples, blend| {
            pipeline(
                label,
                layout,
                "vertex",
                &vertex_buffers,
                fragment,
                format,
                samples,
                blend,
            )
        };
        Self {
            sprite: quads("sprite", &plain, "sprite", TEXTURE_FORMAT, 1, Some(blend)),
            screen_sprite: quads(
                "screen sprite",
                &plain,
                "sprite",
                screen_format,
                SCREEN_SAMPLES,
                Some(blend),
            ),
            keyboard: quads(
                "keyboard",
                &with_texture,
                "keyboard",
                TEXTURE_FORMAT,
                1,
                Some(blend),
            ),
            bend: quads("bend", &with_params, "bend", TEXTURE_FORMAT, 1, Some(blend)),
            // A blur pass replaces the image rather than adding a layer to it.
            blur: quads("blur", &with_params, "blur", TEXTURE_FORMAT, 1, None),
            mipmap: pipeline(
                "mipmap",
                &plain,
                "mipmap_vertex",
                &[],
                "mipmap",
                TEXTURE_FORMAT,
                1,
                None,
            ),
        }
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        command: &Command,
        on_screen: bool,
        params: Option<&wgpu::BindGroup>,
    ) {
        debug_assert!(
            !on_screen || matches!(command.effect, Effect::Sprite),
            "effects only draw into textures"
        );
        let offset = |index: u32| index * size_of::<Params>() as u32;
        match &command.effect {
            Effect::Sprite if on_screen => pass.set_pipeline(&self.screen_sprite),
            Effect::Sprite => pass.set_pipeline(&self.sprite),
            Effect::Keyboard { hits } => {
                pass.set_pipeline(&self.keyboard);
                pass.set_bind_group(1, hits.bind_group(super::Filter::Nearest), &[]);
            }
            Effect::Bend { params: index } => {
                pass.set_pipeline(&self.bend);
                pass.set_bind_group(1, params, &[offset(*index)]);
            }
            Effect::Blur { params: index } => {
                pass.set_pipeline(&self.blur);
                pass.set_bind_group(1, params, &[offset(*index)]);
            }
        }
        pass.set_bind_group(0, command.texture.bind_group(command.filter), &[]);
        let clip = command.clip;
        pass.set_scissor_rect(clip.x0, clip.y0, clip.x1 - clip.x0, clip.y1 - clip.y0);
        pass.draw_indexed(command.indices.clone(), 0, 0..1);
    }
}
