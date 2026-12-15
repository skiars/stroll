use anyhow::{Context as _, Result};
use gpui::{BackdropBlur, DevicePixels, Size, size};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLDevice,
    MTLLibrary, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPipelineState, MTLScissorRect, MTLSize, MTLStorageMode, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage,
};
use std::{mem, ptr};

use super::{new_command_encoder_for_texture, pipeline_descriptor};

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

pub(super) struct Renderer {
    downsample: Pipeline,
    horizontal: Pipeline,
    vertical: Pipeline,
    composite: Pipeline,
    copy: Pipeline,
    scene: Option<Texture>,
    original: Option<Texture>,
    reduced: Option<Texture>,
    scratch: Option<Texture>,
    filtered: Option<Texture>,
}

// Match the float4 fields in BackdropParams in shaders.metal.
#[repr(C, align(16))]
struct Params {
    bounds: [f32; 4],
    clip: [f32; 4],
    corners: [f32; 4],
    kernel: [f32; 4],
    sample: [f32; 4],
    taps: [[f32; 4]; 16],
}

impl Renderer {
    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        let pipeline = |fragment| {
            let descriptor = pipeline_descriptor(
                library,
                fragment,
                "backdrop_vertex",
                fragment,
                MTLPixelFormat::BGRA8Unorm,
            )?;
            device
                .newRenderPipelineStateWithDescriptor_error(&descriptor)
                .with_context(|| format!("creating {fragment} render pipeline"))
        };
        Ok(Self {
            downsample: pipeline("backdrop_downsample")?,
            horizontal: pipeline("backdrop_horizontal")?,
            vertical: pipeline("backdrop_vertical")?,
            composite: pipeline("backdrop_composite")?,
            copy: pipeline("backdrop_copy")?,
            scene: None,
            original: None,
            reduced: None,
            scratch: None,
            filtered: None,
        })
    }

    pub(super) fn scene_texture(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        viewport: Size<DevicePixels>,
    ) -> Result<Texture> {
        texture(
            device,
            &mut self.scene,
            viewport.width.0 as usize,
            viewport.height.0 as usize,
        )
    }

    pub(super) fn draw(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        commands: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        viewport: Size<DevicePixels>,
        blur: BackdropBlur,
    ) -> Result<()> {
        let bounds = blur.bounds.intersect(&blur.content_mask.bounds);
        let clamp_x = |x: f32| x.clamp(0., viewport.width.0 as f32) as usize;
        let clamp_y = |y: f32| y.clamp(0., viewport.height.0 as f32) as usize;
        let left = clamp_x(bounds.left().0.floor());
        let top = clamp_y(bounds.top().0.floor());
        let right = clamp_x(bounds.right().0.ceil());
        let bottom = clamp_y(bounds.bottom().0.ceil());
        if right <= left || bottom <= top {
            return Ok(());
        }
        let margin = blur.sampling_margin() as usize;
        let sample_x = left.saturating_sub(margin);
        let sample_y = top.saturating_sub(margin);
        let width = (right + margin).min(viewport.width.0 as usize) - sample_x;
        let height = (bottom + margin).min(viewport.height.0 as usize) - sample_y;
        let kernel = blur.kernel();
        let scale = kernel.scale as usize;
        let original = texture(device, &mut self.original, width, height)?;
        let filtered_width = width.div_ceil(scale);
        let filtered_height = height.div_ceil(scale);
        let filtered_size = size(
            DevicePixels(filtered_width as i32),
            DevicePixels(filtered_height as i32),
        );
        let scratch = texture(device, &mut self.scratch, filtered_width, filtered_height)?;
        let filtered = texture(device, &mut self.filtered, filtered_width, filtered_height)?;
        let blit = commands
            .blitCommandEncoder()
            .context("creating backdrop blit encoder")?;
        // SAFETY: The rectangles fit both same-format, single-sample textures.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target, 0, 0,
                MTLOrigin { x: sample_x, y: sample_y, z: 0 },
                MTLSize { width, height, depth: 1 },
                &original, 0, 0, MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        let params = Params {
            bounds: [
                blur.bounds.left().0,
                blur.bounds.top().0,
                blur.bounds.right().0,
                blur.bounds.bottom().0,
            ],
            clip: [
                bounds.left().0,
                bounds.top().0,
                bounds.right().0,
                bounds.bottom().0,
            ],
            corners: [
                blur.corner_radii.top_left.0,
                blur.corner_radii.top_right.0,
                blur.corner_radii.bottom_right.0,
                blur.corner_radii.bottom_left.0,
            ],
            kernel: [
                scale as f32,
                kernel.pairs as f32,
                kernel.center,
                blur.saturation,
            ],
            sample: [sample_x as f32, sample_y as f32, blur.opacity, 0.],
            taps: kernel.taps,
        };
        let filter_pass = |pipeline: &Pipeline, source: &Texture, destination: &Texture| {
            let encoder =
                new_command_encoder_for_texture(commands, destination, filtered_size, None)?;
            draw(&encoder, pipeline, source, None, Some(&params));
            Ok::<_, anyhow::Error>(())
        };
        let source = if scale > 1 {
            let reduced = texture(device, &mut self.reduced, filtered_width, filtered_height)?;
            filter_pass(&self.downsample, &original, &reduced)?;
            reduced
        } else {
            original.clone()
        };
        filter_pass(&self.horizontal, &source, &scratch)?;
        filter_pass(&self.vertical, &scratch, &filtered)?;

        let composite = new_command_encoder_for_texture(commands, target, viewport, None)?;
        composite.setScissorRect(MTLScissorRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        });
        draw(
            &composite,
            &self.composite,
            &filtered,
            Some(&original),
            Some(&params),
        );
        Ok(())
    }

    pub(super) fn present(
        &self,
        commands: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        target: &ProtocolObject<dyn MTLTexture>,
        viewport: Size<DevicePixels>,
    ) -> Result<()> {
        let encoder = new_command_encoder_for_texture(
            commands,
            target,
            viewport,
            Some(MTLClearColor {
                red: 0.,
                green: 0.,
                blue: 0.,
                alpha: 0.,
            }),
        )?;
        draw(&encoder, &self.copy, source, None, None);
        Ok(())
    }
}

fn texture(
    device: &ProtocolObject<dyn MTLDevice>,
    cached: &mut Option<Texture>,
    width: usize,
    height: usize,
) -> Result<Texture> {
    if let Some(texture) = cached
        .as_ref()
        .filter(|texture| texture.width() == width && texture.height() == height)
    {
        return Ok(texture.clone());
    }
    let descriptor = MTLTextureDescriptor::new();
    // SAFETY: The size is nonzero and in the range of the scene target.
    unsafe {
        descriptor.setWidth(width);
        descriptor.setHeight(height);
    }
    descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    descriptor.setStorageMode(MTLStorageMode::Private);
    descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    let texture = device
        .newTextureWithDescriptor(&descriptor)
        .context("allocating backdrop render texture")?;
    *cached = Some(texture.clone());
    Ok(texture)
}

fn draw(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
    source: &ProtocolObject<dyn MTLTexture>,
    original: Option<&ProtocolObject<dyn MTLTexture>>,
    params: Option<&Params>,
) {
    encoder.setRenderPipelineState(pipeline);
    // SAFETY: The textures match the fragment bindings and Metal copies the live parameter bytes.
    unsafe {
        encoder.setFragmentTexture_atIndex(Some(source), 0);
        if let Some(original) = original {
            encoder.setFragmentTexture_atIndex(Some(original), 1);
        }
        if let Some(params) = params {
            encoder.setFragmentBytes_length_atIndex(
                ptr::NonNull::from(params).cast(),
                mem::size_of_val(params),
                0,
            );
        }
        encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
    }
    encoder.endEncoding();
}
