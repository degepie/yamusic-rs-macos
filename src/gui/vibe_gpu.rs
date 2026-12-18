//! Живое пятно «Моей волны» на видеокарте.
//!
//! Поток `src/vibe.rs` ведёт состояние воркера оригинала (время, цвета, звук, вспышки), а
//! пиксели вместо процессора считает фрагментный шейдер `vibe.wgsl` — в текстуру wgpu того же
//! устройства, на котором Skia рисует окно. Текстура отдаётся интерфейсу картинкой один раз,
//! дальше перед каждым кадром окна в неё рисуется свежее пятно. Приём подсмотрен у
//! rnqg/yandex-music-rust (`src/gui/wave_visual.rs`); шейдер свой — перенос `Renderer::render`.
//!
//! Основной шейдер — `vibe.frag` (GLSL 330), встроен в программу; `mod glsl` приводит
//! его к GLSL 450 для naga. Если он не собрался, рисует запасной перенос `vibe.wgsl`.
//!
//! Работает, когда окно рисует wgpu (Metal на macOS, Vulkan на Linux). Если устройства нет
//! или ни один шейдер не собрался, пятно, как и раньше, считает процессор.

use super::{App, AppWindow};
use crate::vibe::{GpuFrame, Vibe};

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState};
use std::cell::RefCell;
use std::future::Future;

/// Потолок стороны текстуры: дальше разница на глаз не видна, а память растёт квадратом.
const MAX_SIDE: f32 = 2048.0;

#[derive(Default)]
struct Gpu {
    painter: Option<Painter>,
    /// Наш шейдер не собрался: до перезапуска пятно считает процессор.
    failed: bool,
    /// Основной шейдер уже пробовали собрать (удачно или нет).
    glsl_tried: bool,
    /// Кадр от потока, ещё не нарисованный.
    pending: Option<GpuFrame>,
    vibe: Option<Vibe>,
    /// Текстура уже отдана интерфейсу.
    shown: bool,
    /// Сторона холста пятна на экране, логические px (0 — ещё не известна).
    canvas: f32,
    /// Видимая часть холста в долях: x0, y0, x1, y1.
    crop: Option<[f32; 4]>,
}

/// Текстура под видимую часть холста, пиксель в пиксель с экраном (не больше `MAX_SIDE`).
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    width: u32,
    height: u32,
    /// Сторона всего холста в пикселях текстуры.
    side: f32,
    /// Левый верхний угол текстуры на холсте, px текстуры.
    offset: [f32; 2],
}

impl Layout {
    fn new(canvas: f32, scale: f32, crop: [f32; 4]) -> Layout {
        let full = if canvas > 0.0 { canvas * scale } else { 650.0 };
        let [x0, y0, x1, y1] = crop;
        let (w, h) = ((x1 - x0).max(0.0) * full, (y1 - y0).max(0.0) * full);
        let k = (MAX_SIDE / w.max(h).max(1.0)).min(1.0);
        let side = full * k;
        Layout {
            width: (w * k).ceil().max(1.0) as u32,
            height: (h * k).ceil().max(1.0) as u32,
            side,
            offset: [(x0 * side).floor(), (y0 * side).floor()],
        }
    }

    fn row(&self) -> [f32; 4] {
        [self.side, self.offset[0], self.offset[1], 0.0]
    }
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
    if !g.glsl_tried {
        g.glsl_tried = true;
        match glsl::fragment(glsl::SOURCE).ok_or_else(|| "нет void main()".to_string()).and_then(|f| Painter::new(device, Kind::Glsl(f))) {
            Ok(p) => {
                yamusic_core::config::log("пятно на видеокарте: шейдер vibe.frag");
                g.painter = Some(p);
                g.shown = false;
                if let Some(v) = &g.vibe {
                    v.set_gpu(true);
                }
            }
            Err(e) => yamusic_core::config::log(format!("пятно на видеокарте: vibe.frag не собрался, рисует запасной: {e}")),
        }
    }
    if g.painter.is_none() && !g.failed {
        match Painter::new(device, Kind::Ours) {
            Ok(p) => {
                yamusic_core::config::log("пятно на видеокарте: запасной шейдер vibe.wgsl");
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
    let layout = Layout::new(g.canvas, ui.window().scale_factor(), g.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]));
    let Some(painter) = &mut g.painter else { return };
    if painter.layout != Some(layout) {
        painter.resize(device, layout);
        g.shown = false;
    }
    let Some(frame) = g.pending.take() else { return };
    painter.draw(queue, device, &frame);
    if !g.shown {
        // Картинку из текстуры ставим только при новой текстуре: новая Image каждый кадр
        // сбивала бы кэш Skia.
        if let Some(texture) = &painter.texture {
            if let Ok(image) = Image::try_from(texture.clone()) {
                let app = ui.global::<App>();
                app.set_vibe_x(layout.offset[0] / layout.side);
                app.set_vibe_y(layout.offset[1] / layout.side);
                app.set_vibe_w(layout.width as f32 / layout.side);
                app.set_vibe_h(layout.height as f32 / layout.side);
                app.set_vibe_frame(image);
                g.shown = true;
            }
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

/// Сторона холста пятна на экране (логические px).
pub(super) fn canvas(side: f32) {
    GPU.with_borrow_mut(|g| g.canvas = side);
}

/// Видимая часть холста в долях.
pub(super) fn crop(crop: [f32; 4]) {
    GPU.with_borrow_mut(|g| g.crop = Some(crop));
}

/// Страница волны скрыта и картинка снята: при возвращении текстуру отдать заново.
pub(super) fn hidden() {
    GPU.with_borrow_mut(|g| {
        g.shown = false;
        // Брошенный кадр — тоже «показан»: иначе поток ждёт подтверждения и встаёт навсегда.
        if g.pending.take().is_some() {
            if let Some(v) = &g.vibe {
                v.frame_shown();
            }
        }
    });
}

enum Kind {
    /// `vibe.wgsl`.
    Ours,
    /// `vibe.frag`, приведённый к GLSL 450 (`glsl::fragment`).
    Glsl(String),
}

struct Painter {
    /// Блок `Wave` основного шейдера (`glsl::uniforms`), а не запасного.
    glsl: bool,
    layout: Option<Layout>,
    texture: Option<wgpu::Texture>,
    view: Option<wgpu::TextureView>,
    pipeline: wgpu::RenderPipeline,
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl Painter {
    fn new(device: &wgpu::Device, kind: Kind) -> Result<Painter, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vibe"),
            source: wgpu::ShaderSource::Wgsl(include_str!("vibe.wgsl").into()),
        });
        let glsl = match &kind {
            Kind::Ours => None,
            Kind::Glsl(glsl) => Some(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("vibe glsl"),
                source: wgpu::ShaderSource::Glsl {
                    shader: glsl.as_str().into(),
                    stage: wgpu::naga::ShaderStage::Fragment,
                    defines: Default::default(),
                },
            })),
        };
        let (fragment, entry) = match &glsl {
            Some(m) => (m, "main"),
            None => (&module, "fs"),
        };
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("vibe"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: fragment,
                entry_point: Some(entry),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibe"),
            size: 16 * if glsl.is_some() { GLSL_ROWS } else { OUR_ROWS } as u64,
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
        Ok(Painter { glsl: glsl.is_some(), layout: None, texture: None, view: None, pipeline, buffer, group })
    }

    fn resize(&mut self, device: &wgpu::Device, layout: Layout) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibe"),
            size: wgpu::Extent3d { width: layout.width, height: layout.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        self.view = Some(texture.create_view(&Default::default()));
        self.texture = Some(texture);
        self.layout = Some(layout);
    }

    fn draw(&self, queue: &wgpu::Queue, device: &wgpu::Device, frame: &GpuFrame) {
        let (Some(view), Some(layout)) = (&self.view, self.layout) else { return };
        let rows = if self.glsl {
            glsl::uniforms(frame, &layout).to_vec()
        } else {
            let mut rows = frame.0.to_vec();
            rows.push(layout.row());
            rows
        };
        let bytes: Vec<u8> = rows.iter().flatten().flat_map(|v| v.to_ne_bytes()).collect();
        queue.write_buffer(&self.buffer, 0, &bytes);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibe"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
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

/// Строк по 16 байт в блоке `Wave` нашего шейдера: кадр потока и `Layout::row`.
const OUR_ROWS: usize = 10;
/// Строк по 16 байт в блоке `Wave` основного шейдера (`glsl::fragment`).
const GLSL_ROWS: usize = 11;

/// Основной шейдер «Моей волны» (`vibe.frag`, GLSL 330): приведение к GLSL 450 для naga
/// и юниформы под его блок `Wave`.
mod glsl {
    /// Текст шейдера, как он лежит в репозитории.
    pub const SOURCE: &str = include_str!("vibe.frag");

    /// GLSL 330 → GLSL 450 для naga. Юниформы шейдера — поля блока `Wave` с теми же именами
    /// (`super::GLSL_ROWS` строк, `uniforms`). Видимую часть холста уже вырезала текстура,
    /// поэтому `uCrop` — весь холст, а `gl_FragCoord` — координаты на холсте с осью y вверх,
    /// как у OpenGL (сдвиг `vView`). Вывод шейдера — с умноженной альфой, текстура — без неё.
    pub fn fragment(glsl: &str) -> Option<String> {
        let mut shader = String::from(
            "#version 450\nlayout(location=0) out vec4 waveColor;\n\
             layout(std140, set=0, binding=0) uniform Wave {\n\
             vec2 uRes; float uTime; float uOpacity;\n\
             vec3 uColor[6]; vec4 uAudio; vec4 uReact; vec4 vView; int uCircles; };\n\
             #define uCrop vec4(0.0, 0.0, uRes)\n\
             vec4 vibeCoord;\nvec4 fragColor;\n",
        );
        let mut main = false;
        for line in glsl.lines() {
            let t = line.trim();
            if t.starts_with("#version") || t.starts_with("uniform ") || t.starts_with("precision ") || t == "out vec4 fragColor;" {
                continue;
            }
            if t == "void main() {" {
                main = true;
                shader.push_str("void vibe() {\n");
                continue;
            }
            shader.push_str(&line.replace("gl_FragCoord", "vibeCoord"));
            shader.push('\n');
        }
        shader.push_str(
            "void main() {\n\
             vibeCoord = vec4(gl_FragCoord.x + vView.y, uRes.y - gl_FragCoord.y - vView.z, gl_FragCoord.zw);\n\
             vibe();\n\
             waveColor = fragColor.a > 0.0 ? vec4(min(fragColor.rgb / fragColor.a, vec3(1.0)), fragColor.a) : vec4(0.0);\n\
             }\n",
        );
        main.then_some(shader)
    }

    /// Строки блока `Wave` из кадра потока (`vibe::GpuFrame`: время, прозрачность, число кругов,
    /// шесть цветов, звук, вспышки) и место текстуры на холсте (`Layout::row`).
    pub fn uniforms(frame: &crate::vibe::GpuFrame, layout: &super::Layout) -> [[f32; 4]; super::GLSL_ROWS] {
        let f = &frame.0;
        let side = layout.side;
        let mut rows = [[0.0; 4]; super::GLSL_ROWS];
        rows[0] = [side, side, f[0][0], f[0][1]];
        rows[1..7].copy_from_slice(&f[1..7]);
        rows[7] = f[7];
        rows[8] = f[8];
        rows[9] = layout.row();
        rows[10][0] = f32::from_bits(f[0][2] as i32 as u32);
        rows
    }

    #[cfg(test)]
    mod tests {
        /// Встроенный шейдер приводится к GLSL 450 и проходит проверку naga — как у wgpu.
        #[test]
        fn shader_builds() {
            use wgpu::naga;
            let src = super::fragment(super::SOURCE).expect("нет void main()");
            let module = naga::front::glsl::Frontend::default()
                .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &src)
                .unwrap_or_else(|e| panic!("naga: {}", e.emit_to_string(&src)));
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .expect("проверка naga");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Будущее нативного wgpu готово почти сразу: ждём его без исполнителя.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::yield_now();
        }
    }

    /// `vibe.frag` на видеокарте рисует тот же кадр, что формула `paint_disc` на процессоре:
    /// текстура читается обратно и сравнивается с холстом запасного пути. Без видеокарты
    /// (CI) тест пропускается.
    #[test]
    fn gpu_matches_cpu_formula() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let Ok(adapter) = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("видеокарты нет — сверка шейдера пропущена");
            return;
        };
        let (device, queue) = block_on(adapter.request_device(&Default::default())).expect("устройство");
        let res = crate::vibe::RES;
        for (time, audio, react) in [(18.0, 0.0, 0.0), (1234.5, 0.6, 0.0), (300.2, 0.2, 0.9)] {
            let (frame, cpu) = crate::vibe::reference(time, audio, react);
            let shader = glsl::fragment(glsl::SOURCE).expect("шейдер");
            let mut painter = Painter::new(&device, Kind::Glsl(shader)).expect("конвейер");
            painter.resize(&device, Layout::new(res as f32, 1.0, [0.0, 0.0, 1.0, 1.0]));
            painter.draw(&queue, &device, &frame);
            let row = (res as u32 * 4).div_ceil(256) * 256;
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (row * res as u32) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                painter.texture.as_ref().unwrap().as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
                },
                wgpu::Extent3d { width: res as u32, height: res as u32, depth_or_array_layers: 1 },
            );
            queue.submit([encoder.finish()]);
            buffer.map_async(wgpu::MapMode::Read, .., |r| r.expect("чтение"));
            device.poll(wgpu::PollType::wait_indefinitely()).expect("ожидание");
            let data = buffer.get_mapped_range(..).expect("буфер").to_vec();
            let (mut bad, mut worst) = (0usize, 0u32);
            for y in 0..res {
                for x in 0..res {
                    let g = &data[y as usize * row as usize + x * 4..][..4];
                    // Текстура без умноженной альфы, холст — с ней.
                    let a = g[3] as u32;
                    let gpu = [g[0], g[1], g[2]].map(|c| (c as u32 * a + 127) / 255);
                    let c = cpu[y * res + x];
                    let d = gpu[0].abs_diff(c.r as u32).max(gpu[1].abs_diff(c.g as u32)).max(gpu[2].abs_diff(c.b as u32)).max(a.abs_diff(c.a as u32));
                    worst = worst.max(d);
                    if d > 2 {
                        bad += 1;
                    }
                }
            }
            println!("время {time}: расходятся {bad} пикселей, максимум {worst} из 255 ({})", adapter.get_info().name);
            assert!(bad * 1000 < res * res, "время {time}: шейдер и формула расходятся в {bad} пикселях, максимум {worst}");
        }
    }
}
