//! Textures and the device handle needed to create them.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Image;

/// Format of every texture the app draws into or samples, except the window
/// surface. Not sRGB: colors are blended as stored, like the UI was designed.
pub const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// How a texture is sampled when it is not drawn one to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    Linear,
    /// Linear between texels and mip levels. The texture needs a mip chain,
    /// see [`Canvas::generate_mipmaps`](super::Canvas::generate_mipmaps).
    Trilinear,
}

/// Creates textures. Cloning is cheap and refers to the same device.
#[derive(Clone)]
pub struct Gfx(Rc<Shared>);

struct Shared {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture_layout: wgpu::BindGroupLayout,
    nearest: wgpu::Sampler,
    linear: wgpu::Sampler,
    trilinear: wgpu::Sampler,
    max_texture_size: u32,
}

/// A texture on the GPU. Cloning is cheap and refers to the same texture.
#[derive(Clone)]
pub struct Texture(Rc<TextureInner>);

struct TextureInner {
    id: u64,
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    /// The first mip level only, for rendering into.
    target_view: wgpu::TextureView,
    nearest: wgpu::BindGroup,
    linear: wgpu::BindGroup,
    trilinear: wgpu::BindGroup,
    queue: wgpu::Queue,
}

impl Gfx {
    pub(super) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = |label, filter, mipmap_filter, lod_max_clamp| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                mag_filter: filter,
                min_filter: filter,
                mipmap_filter,
                // The plain samplers never look past the first level, so a mip
                // chain that was not generated this frame is never read.
                lod_max_clamp,
                ..Default::default()
            })
        };
        let nearest = sampler(
            "nearest",
            wgpu::FilterMode::Nearest,
            wgpu::MipmapFilterMode::Nearest,
            0.0,
        );
        let linear = sampler(
            "linear",
            wgpu::FilterMode::Linear,
            wgpu::MipmapFilterMode::Nearest,
            0.0,
        );
        let trilinear = sampler(
            "trilinear",
            wgpu::FilterMode::Linear,
            wgpu::MipmapFilterMode::Linear,
            32.0,
        );
        let max_texture_size = device.limits().max_texture_dimension_2d;
        Self(Rc::new(Shared {
            device,
            queue,
            texture_layout,
            nearest,
            linear,
            trilinear,
            max_texture_size,
        }))
    }

    pub(super) fn device(&self) -> &wgpu::Device {
        &self.0.device
    }

    pub(super) fn queue(&self) -> &wgpu::Queue {
        &self.0.queue
    }

    pub(super) fn texture_layout(&self) -> &wgpu::BindGroupLayout {
        &self.0.texture_layout
    }

    /// Largest width and height a texture can have.
    pub fn max_texture_size(&self) -> u32 {
        self.0.max_texture_size
    }

    /// A texture filled by the CPU, see [`Texture::upload`]. Starts transparent.
    pub fn texture(&self, width: u32, height: u32) -> Texture {
        self.create(width, height, 1, wgpu::TextureUsages::COPY_DST)
    }

    pub fn texture_from_image(&self, image: &Image) -> Texture {
        let texture = self.texture(image.width, image.height);
        texture.upload(&image.pixels);
        texture
    }

    /// A texture to draw into.
    pub fn render_target(&self, width: u32, height: u32) -> Texture {
        self.create(width, height, 1, wgpu::TextureUsages::RENDER_ATTACHMENT)
    }

    /// A texture to draw into, with room for a full mip chain.
    pub fn render_target_with_mipmaps(&self, width: u32, height: u32) -> Texture {
        let levels = width.max(height).max(1).ilog2() + 1;
        self.create(
            width,
            height,
            levels,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        )
    }

    fn create(
        &self,
        width: u32,
        height: u32,
        mip_level_count: u32,
        usage: wgpu::TextureUsages,
    ) -> Texture {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        let width = width.clamp(1, self.0.max_texture_size);
        let height = height.clamp(1, self.0.max_texture_size);
        // The size may have been clamped below what the level count assumed.
        let mip_level_count = mip_level_count.min(width.max(height).ilog2() + 1);
        let texture = self.0.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let full_view = texture.create_view(&Default::default());
        let target_view = mip_view(&texture, 0);
        Texture(Rc::new(TextureInner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            nearest: self.bind(&full_view, &self.0.nearest),
            linear: self.bind(&full_view, &self.0.linear),
            trilinear: self.bind(&full_view, &self.0.trilinear),
            texture,
            target_view,
            queue: self.0.queue.clone(),
        }))
    }

    fn bind(&self, view: &wgpu::TextureView, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
        self.0.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.0.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    }

    /// Views for building the mip chain of `texture`: for every level past
    /// the first, the level above to read and the level itself to write.
    pub(super) fn mip_steps(&self, texture: &Texture) -> Vec<(wgpu::BindGroup, wgpu::TextureView)> {
        let texture = &texture.0.texture;
        (1..texture.mip_level_count())
            .map(|level| {
                let source = self.bind(&mip_view(texture, level - 1), &self.0.linear);
                (source, mip_view(texture, level))
            })
            .collect()
    }
}

fn mip_view(texture: &wgpu::Texture, level: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        base_mip_level: level,
        mip_level_count: Some(1),
        ..Default::default()
    })
}

impl Texture {
    pub fn width(&self) -> u32 {
        self.0.width
    }

    pub fn height(&self) -> u32 {
        self.0.height
    }

    /// Replace the whole content with RGBA pixels, top row first. Visible to
    /// everything drawn in the frame that is being recorded.
    pub fn upload(&self, pixels: &[u8]) {
        self.0.queue.write_texture(
            self.0.texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.0.width * 4),
                rows_per_image: None,
            },
            self.0.texture.size(),
        );
    }

    pub(super) fn is_same(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }

    pub(super) fn target_view(&self) -> &wgpu::TextureView {
        &self.0.target_view
    }

    pub(super) fn bind_group(&self, filter: Filter) -> &wgpu::BindGroup {
        match filter {
            Filter::Nearest => &self.0.nearest,
            Filter::Linear => &self.0.linear,
            Filter::Trilinear => &self.0.trilinear,
        }
    }
}
