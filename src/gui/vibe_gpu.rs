//! Живое пятно «Моей волны» на видеокарте.
//!
//! Поток `src/vibe.rs` ведёт состояние воркера оригинала (время, цвета, звук, вспышки), а
//! пиксели вместо процессора считает фрагментный шейдер `vibe.wgsl` — в текстуру wgpu того же
//! устройства, на котором Skia рисует окно. Текстура отдаётся интерфейсу картинкой один раз,
//! дальше перед каждым кадром окна в неё рисуется свежее пятно. Приём подсмотрен у
//! rnqg/yandex-music-rust (`src/gui/wave_visual.rs`); шейдер свой — перенос `Renderer::render`.
//!
//! Работает, когда окно рисует wgpu (Metal на macOS, Vulkan на Linux). Если устройства нет
//! или шейдер не собрался, пятно, как и раньше, считает процессор.

use super::{App, AppWindow};
use crate::vibe::{GpuFrame, Vibe};

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState};
use std::cell::RefCell;
use std::future::Future;

/// Сторона холста оригинала (`desktopSizePx`): видеокарте половинный счёт не нужен.
const SIDE: u32 = 650;

#[derive(Default)]
struct Gpu {
    painter: Option<Painter>,
    /// Шейдер не собрался: до перезапуска пятно считает процессор.
    failed: bool,
    /// Кадр от потока, ещё не нарисованный.
    pending: Option<GpuFrame>,
    vibe: Option<Vibe>,
    /// Текстура уже отдана интерфейсу.
    shown: bool,
}

thread_local! {
    static GPU: RefCell<Gpu> = RefCell::default();
}

/// Окно рисует видеокарта. На программной поверхности оповещение о кадре не ставим: оно
/// выключает частичную перерисовку.
fn wanted() -> bool {
    match std::env::var("YAMUSIC_RENDERER") {
        Ok(r) => r == "skia",
        Err(_) => crate::GPU_STARTED.load(std::sync::atomic::Ordering::Relaxed),
    }
}

pub(super) fn attach(ui: &AppWindow) {
    if !wanted() {
        return;
    }
    let weak = ui.as_weak();
    let result = ui.window().set_rendering_notifier(move |stage, api| match stage {
        RenderingState::RenderingTeardown => {
            GPU.with_borrow_mut(|g| {
                g.painter = None;
                g.shown = false;
                g.pending = None;
                if let Some(v) = &g.vibe {
                    v.set_gpu(false);
                    v.frame_shown();
                }
            });
            if let Some(ui) = weak.upgrade() {
                ui.global::<App>().set_vibe_frame(Image::default());
            }
        }
        RenderingState::BeforeRendering => {
            let GraphicsAPI::WGPU30 { device, queue, .. } = api else { return };
            let Some(ui) = weak.upgrade() else { return };
            GPU.with_borrow_mut(|g| draw(g, &ui, device, queue));
        }
        _ => {}
    });
    if let Err(e) = result {
        yamusic_core::config::log(format!("пятно на видеокарте: {e:?}"));
    }
}

fn draw(g: &mut Gpu, ui: &AppWindow, device: &wgpu::Device, queue: &wgpu::Queue) {
    if g.painter.is_none() && !g.failed {
        match Painter::new(device) {
            Ok(p) => {
                g.painter = Some(p);
                if let Some(v) = &g.vibe {
                    v.set_gpu(true);
                }
            }
            Err(e) => {
                g.failed = true;
                yamusic_core::config::log(format!("пятно на видеокарте: шейдер не собрался: {e}"));
                return;
            }
        }
    }
    let (Some(painter), Some(frame)) = (&g.painter, g.pending.take()) else { return };
    painter.draw(queue, device, &frame);
    if !g.shown {
        // Картинку из текстуры ставим один раз: новая Image каждый кадр сбивала бы кэш Skia.
        if let Ok(image) = Image::try_from(painter.texture.clone()) {
            let app = ui.global::<App>();
            app.set_vibe_x(0.0);
            app.set_vibe_y(0.0);
            app.set_vibe_w(1.0);
            app.set_vibe_h(1.0);
            app.set_vibe_frame(image);
            g.shown = true;
        }
    }
    if let Some(v) = &g.vibe {
        v.frame_shown();
    }
}

/// Поток пятна запущен: если видеокарта уже готова, пусть шлёт параметры, а не пиксели.
pub(super) fn bind(vibe: &Vibe) {
    GPU.with_borrow_mut(|g| {
        if g.painter.is_some() {
            vibe.set_gpu(true);
        }
        g.vibe = Some(vibe.clone());
    });
}

/// Кадр для видеокарты: нарисуется перед следующей перерисовкой окна.
pub(super) fn submit(ui: &AppWindow, frame: GpuFrame) {
    GPU.with_borrow_mut(|g| g.pending = Some(frame));
    ui.window().request_redraw();
}

/// Страница волны скрыта и картинка снята: при возвращении текстуру отдать заново.
pub(super) fn hidden() {
    GPU.with_borrow_mut(|g| {
        g.shown = false;
        g.pending = None;
    });
}

struct Painter {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl Painter {
    fn new(device: &wgpu::Device) -> Result<Painter, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vibe"),
            source: wgpu::ShaderSource::Wgsl(include_str!("vibe.wgsl").into()),
        });
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("vibe"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibe"),
            size: wgpu::Extent3d { width: SIDE, height: SIDE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibe"),
            size: std::mem::size_of::<GpuFrame>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
        });
        // Ошибка проверки приходит готовой: у нативного wgpu будущее уже разрешено.
        let mut pop = std::pin::pin!(scope.pop());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        if let std::task::Poll::Ready(Some(e)) = pop.as_mut().poll(&mut cx) {
            return Err(e.to_string());
        }
        Ok(Painter { texture, view, pipeline, buffer, group })
    }

    fn draw(&self, queue: &wgpu::Queue, device: &wgpu::Device, frame: &GpuFrame) {
        let bytes: Vec<u8> = frame.0.iter().flatten().flat_map(|v| v.to_ne_bytes()).collect();
        queue.write_buffer(&self.buffer, 0, &bytes);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibe"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}
