//! Живое пятно «Моей волны» на видеокарте.
//!
//! Поток `src/vibe.rs` ведёт состояние воркера оригинала (время, цвета, звук, вспышки), а
//! пиксели вместо процессора считает фрагментный шейдер `vibe.wgsl` — в текстуру wgpu того же
//! устройства, на котором Skia рисует окно. Текстура отдаётся интерфейсу картинкой один раз,
//! дальше перед каждым кадром окна в неё рисуется свежее пятно. Приём подсмотрен у
//! rnqg/yandex-music-rust (`src/gui/wave_visual.rs`); шейдер свой — перенос `Renderer::render`.
//!
//! Сам шейдер — родной, из воркера оригинала: как шрифты и иконки (`yamusic_core::data::assets`),
//! он не лежит в репозитории, а берётся из установленного приложения или один раз скачивается
//! с веб-версии в кэш (`mod original`). Пока его нет или он не собрался, рисует наш перенос.
//!
//! Работает, когда окно рисует wgpu (Metal на macOS, Vulkan на Linux). Если устройства нет
//! или ни один шейдер не собрался, пятно, как и раньше, считает процессор.

use super::{App, AppWindow};
use crate::vibe::{GpuFrame, Vibe};

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState};
use std::cell::RefCell;
use std::future::Future;

/// Потолок стороны текстуры: дальше разница на глаз не видна, а память растёт квадратом.
#[cfg(not(target_os = "macos"))]
const MAX_SIDE: f32 = 2048.0;
/// На маке шейдер при 2048 px брал ~20% видеокарты M1 из 29% у всего приложения, при 512 — ~3%.
/// Пятно размытое (холст оригинала — 650 px): кадр расходится с полным не больше чем на 5 из 255.
#[cfg(target_os = "macos")]
const MAX_SIDE: f32 = 512.0;

#[derive(Default)]
struct Gpu {
    painter: Option<Painter>,
    /// Наш шейдер не собрался: до перезапуска пятно считает процессор.
    failed: bool,
    /// Родной шейдер уже пробовали собрать (удачно или нет).
    original_tried: bool,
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
    /// Видеокарта пятно не рисует: окно ушло на программную отрисовку или ни один шейдер не
    /// собрался. Тогда «Движение волны» выключается, процессор пятно не считает.
    static LOST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Плавный ресайз уже настроен у слоя Metal нынешнего окна. На macOS закрытое окно
    /// удаляется, у нового свой слой: сброс в `RenderingTeardown`.
    static SMOOTH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Пятно может рисовать видеокарта. Нет — значит, остаётся неподвижная картинка. Пока ищется
/// родной шейдер, тоже картинка: не показываем ни свой перенос, ни счёт на процессоре.
pub(super) fn usable() -> bool {
    wanted() && !LOST.get() && original::DONE.load(std::sync::atomic::Ordering::Acquire)
}

/// Видеокарта пятно не нарисует: один раз в журнал, и страница волны выключает движение.
fn lose(why: &str) {
    if LOST.replace(true) {
        return;
    }
    yamusic_core::config::log(format!("пятно на видеокарте: {why} — движение волны выключено, чтобы не грузить процессор"));
    slint::Timer::single_shot(std::time::Duration::ZERO, super::pages::wave::vibe_gpu_lost);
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
    original::fetch();
    let weak = ui.as_weak();
    let result = ui.window().set_rendering_notifier(move |stage, api| match stage {
        RenderingState::RenderingTeardown => {
            SMOOTH.set(false);
            GPU.with_borrow_mut(|g| {
                g.painter = None;
                // Новое окно (на macOS — после закрытия) снова собирает родной шейдер, а не свой перенос.
                g.original_tried = false;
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
            // Слой Metal появляется с первым кадром: тогда и настраиваем плавный ресайз.
            #[cfg(target_os = "macos")]
            {
                if !SMOOTH.replace(true) {
                    if let Some(ui) = weak.upgrade() {
                        crate::platform::sys::smooth_resize(ui.window());
                    }
                }
            }
            let GraphicsAPI::WGPU30 { device, queue, .. } = api else {
                // Просили видеокарту, а окно рисует программно (тихий откат цепочки рендереров).
                lose("окно рисуется без видеокарты");
                return;
            };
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
    if !original::DONE.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    if !g.original_tried {
        g.original_tried = true;
        if let Some(glsl) = original::READY.get() {
            match original::fragment(glsl).ok_or_else(|| "незнакомый шаблон".to_string()).and_then(|f| Painter::new(device, Kind::Original(f))) {
                Ok(p) => {
                    yamusic_core::config::log("пятно на видеокарте: родной шейдер Яндекса");
                    g.painter = Some(p);
                    g.shown = false;
                    if let Some(v) = &g.vibe {
                        v.set_gpu(true);
                    }
                }
                Err(e) => yamusic_core::config::log(format!("пятно на видеокарте: родной шейдер не собрался, рисует свой: {e}")),
            }
        }
    }
    if g.painter.is_none() && !g.failed {
        match Painter::new(device, Kind::Ours) {
            Ok(p) => {
                yamusic_core::config::log("пятно на видеокарте: родного шейдера нет — свой перенос vibe.wgsl");
                g.painter = Some(p);
                if let Some(v) = &g.vibe {
                    v.set_gpu(true);
                }
            }
            Err(e) => {
                g.failed = true;
                lose(&format!("шейдер не собрался: {e}"));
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
    original::fetch();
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
    /// Шаблон оригинала, приведённый к GLSL 450 (`original::fragment`).
    Original(String),
}

struct Painter {
    original: bool,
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
        let original = match &kind {
            Kind::Ours => None,
            Kind::Original(glsl) => Some(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("vibe original"),
                source: wgpu::ShaderSource::Glsl {
                    shader: glsl.as_str().into(),
                    stage: wgpu::naga::ShaderStage::Fragment,
                    defines: Default::default(),
                },
            })),
        };
        let (fragment, entry) = match &original {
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
            size: 16 * if original.is_some() { ORIGINAL_ROWS } else { OUR_ROWS } as u64,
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
        Ok(Painter { original: original.is_some(), layout: None, texture: None, view: None, pipeline, buffer, group })
    }

    fn resize(&mut self, device: &wgpu::Device, layout: Layout) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibe"),
            size: wgpu::Extent3d { width: layout.width, height: layout.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.view = Some(texture.create_view(&Default::default()));
        self.texture = Some(texture);
        self.layout = Some(layout);
    }

    fn draw(&self, queue: &wgpu::Queue, device: &wgpu::Device, frame: &GpuFrame) {
        let (Some(view), Some(layout)) = (&self.view, self.layout) else { return };
        let rows = if self.original {
            original::uniforms(frame, &layout).to_vec()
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
/// Строк по 16 байт в блоке `Wave` родного шейдера (`original::fragment`).
const ORIGINAL_ROWS: usize = 15;

/// Родной шейдер «Моей волны»: шаблон фрагментного шейдера из воркера оригинала
/// (`vibe-animation-worker`, строкой base64 в чанке). Как шрифты и иконки — в репозитории его
/// нет: берётся из установленного приложения, иначе с веб-версии, и лежит в кэше.
mod original {
    use base64::Engine as _;
    use std::sync::OnceLock;
    use std::time::Duration;
    use yamusic_core::config::{cache_dir, log};

    /// Шаблон, когда фоновый поток его достал.
    pub static READY: OnceLock<String> = OnceLock::new();
    /// Поиск родного шейдера закончен.
    pub static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Начало строки base64 воркера: `/* rollup-plugin-web-worker-loader */`.
    const WORKER: &str = "Lyogcm9sbHVwLXBsdWdpbi13ZWI";
    /// Шаблон фрагментного шейдера с одним проходом внутри воркера.
    const TEMPLATE: &str = r"`\nprecision highp float;\n\nuniform vec2 vScreenSize;";
    /// Кэш старше недели перепроверяется: на сайте мог выйти новый воркер.
    const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
    const WEB: &str = "https://music.yandex.ru/";

    /// Достать шаблон в фоне (один раз за запуск).
    pub fn fetch() {
        static STARTED: OnceLock<()> = OnceLock::new();
        if STARTED.set(()).is_err() {
            return;
        }
        let _ = std::thread::Builder::new().name("vibe-shader".into()).spawn(|| {
            if let Some(t) = load() {
                let _ = READY.set(t);
            }
            // Поиск закончен (с шейдером или без): теперь пятно можно включать.
            DONE.store(true, std::sync::atomic::Ordering::Release);
            let _ = slint::invoke_from_event_loop(crate::gui::pages::wave::vibe_gpu_ready);
        });
    }

    fn load() -> Option<String> {
        let file = cache_dir().join("assets").join("vibe.glsl");
        let cached = std::fs::read_to_string(&file).ok().filter(|s| s.contains("vScreenSize"));
        let fresh = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < MAX_AGE);
        if cached.is_some() && fresh {
            return cached;
        }
        let Some(found) = from_asar().or_else(from_web) else {
            log("родной шейдер «Моей волны» не найден — пятно рисует свой");
            return cached;
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension("part");
        if std::fs::write(&tmp, &found).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
        Some(found)
    }

    /// Шаблон из текста чанка, где воркер лежит строкой base64.
    fn from_chunk(chunk: &str) -> Option<String> {
        // Воркеров в чанке может быть несколько: нужен тот, где есть шаблон.
        chunk.match_indices(WORKER).find_map(|(at, _)| {
            let encoded = &chunk[at..];
            let encoded = &encoded[..encoded.find('"')?];
            let worker = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(encoded).ok()?).ok()?;
            let (_, rest) = worker.split_once(TEMPLATE)?;
            let template = rest.split_once('`')?.0;
            Some(format!("uniform vec2 vScreenSize;{template}").replace(r"\n", "\n"))
        })
    }

    /// Установленное приложение (сейчас только Windows, см. `assets::Asar`).
    fn from_asar() -> Option<String> {
        const CHUNKS: &str = "app/_next/static/chunks";
        let mut asar = yamusic_core::data::assets::Asar::open()?;
        for name in asar.list(CHUNKS).into_iter().filter(|n| n.ends_with(".js")) {
            let path = format!("{CHUNKS}/{name}");
            let Some(head) = asar.read_prefix(&path, 16 * 1024) else { continue };
            if !head.windows(WORKER.len()).any(|w| w == WORKER.as_bytes()) {
                continue;
            }
            if let Some(t) = asar.read(&path).and_then(|b| String::from_utf8(b).ok()).and_then(|c| from_chunk(&c)) {
                return Some(t);
            }
        }
        None
    }

    /// Веб-версия: страница → рантайм webpack → его подгружаемые чанки; воркер в одном из них.
    fn from_web() -> Option<String> {
        let http = yamusic_core::net::http();
        let get = |url: &str| -> Option<String> {
            let r = http.get(url).timeout(Duration::from_secs(15)).send().ok()?;
            r.status().is_success().then(|| r.text().ok()).flatten()
        };
        let page = get(WEB)?;
        // `…/_next/static/chunks/webpack-<hash>.js`: база статики — всё до `static/`.
        let runtime_url = script_urls(&page).into_iter().find(|u| u.contains("/static/chunks/webpack-"))?;
        let base = &runtime_url[..runtime_url.find("static/chunks/")?];
        let runtime = get(&runtime_url)?;
        for chunk in lazy_chunks(&runtime) {
            let Some(text) = get(&format!("{base}{chunk}")) else { continue };
            if text.contains("vibe-animation-worker-init") {
                if let Some(t) = from_chunk(&text) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Адреса `<script src=…>` страницы, абсолютные.
    fn script_urls(page: &str) -> Vec<String> {
        page.split("src=\"")
            .skip(1)
            .filter_map(|s| s.split('"').next())
            .filter(|u| u.contains("/_next/static/") && u.ends_with(".js"))
            .map(|u| if u.starts_with("http") { u.to_string() } else { format!("{}{}", WEB.trim_end_matches('/'), u) })
            .collect()
    }

    /// Пути подгружаемых чанков из `a.u` рантайма webpack: отдельные
    /// `123===e?"static/chunks/…"` и общая таблица `{id:"hash",…}`.
    fn lazy_chunks(runtime: &str) -> Vec<String> {
        let Some(start) = runtime.find("static/chunks/") else { return Vec::new() };
        let body = &runtime[start.saturating_sub(64)..];
        let body = &body[..body.find(".css").unwrap_or(body.len()).min(64 * 1024)];
        let mut out = Vec::new();
        // `ID===e?"static/chunks/"+e+"-HASH.js"` и `ID===e?"static/chunks/NAME.js"`.
        const ARM: &str = "===e?\"";
        for (at, _) in body.match_indices(ARM) {
            let part = &body[at + ARM.len()..];
            let id: String = body[..at].chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
            let Some(lit) = part.split('"').next() else { continue };
            if !lit.starts_with("static/chunks/") {
                continue;
            }
            if lit.ends_with(".js") {
                out.push(lit.to_string());
            } else if let Some(tail) = part.strip_prefix(&format!("{lit}\"+e+\"")).and_then(|t| t.split('"').next()) {
                out.push(format!("{lit}{id}{tail}"));
            }
        }
        // `({7:"0123456789abcdef",…})[e]+".js"` — таблица хешей остальных чанков.
        for (i, _) in body.match_indices(":\"") {
            let id: String = body[..i].chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
            let hash: String = body[i + 2..].chars().take_while(char::is_ascii_hexdigit).collect();
            if !id.is_empty() && hash.len() == 16 && body[i + 2 + 16..].starts_with('"') {
                out.push(format!("static/chunks/{id}-{hash}.js"));
            }
        }
        out.dedup();
        out
    }

    /// Шаблон WebGL → GLSL 450 для naga: юниформы одним блоком (`super::ORIGINAL_ROWS` строк),
    /// подстановки JS-шаблона для прозрачного холста с тремя кругами, ось y как у WebGL и
    /// прозрачность проявления (`vOpacity`, у оригинала это CSS).
    pub fn fragment(glsl: &str) -> Option<String> {
        let mut shader = String::from(
            "#version 450\nlayout(location=0) out vec4 waveColor;\n\
             layout(std140, set=0, binding=0) uniform Wave {\n\
             vec2 vScreenSize; float vTime; float vScale; vec4 vColorBackground;\n\
             vec3 vColor[6]; vec3 vRotation[3]; vec4 vAudio; vec4 vReact;\n\
             vec2 vInteractionPoint; float vInteraction; float vOpacity; vec4 vView; };\n",
        );
        for line in glsl.lines().filter(|l| !(l.trim_start().starts_with("uniform ") || l.trim_start().starts_with("precision "))) {
            if line.contains("${(t=>t?\"color.rgb") {
                shader.push_str("color.rgb = mix(color.rgb, blobColor.rgb, blobColor.a); color.a = max(blobColor.a, color.a);");
            } else if line.contains("${(t=>t?\"gl_FragColor") {
                // Холст оригинала без premultipliedAlpha; текстура у нас тоже без умноженной альфы.
                shader.push_str("waveColor = vec4(color.a > 0.0 ? min(color.rgb / color.a, vec3(1.0)) : vec3(0.0), color.a * vOpacity);");
            } else {
                shader.push_str(line);
            }
            shader.push('\n');
        }
        let shader = shader
            .replace("${lt(e)}", "vec4")
            .replace("${t}", "3")
            .replace("gl_FragCoord.xy", "vec2(gl_FragCoord.x + vView.y, vScreenSize.y - gl_FragCoord.y - vView.z)");
        (!shader.contains("${")).then_some(shader)
    }

    /// Строки блока `Wave` из кадра потока: размер и масштаб сцены, прозрачный фон, цвета,
    /// повороты кругов (`vibe::ROTATION`), звук, вспышки и прозрачность.
    pub fn uniforms(frame: &crate::vibe::GpuFrame, layout: &super::Layout) -> [[f32; 4]; super::ORIGINAL_ROWS] {
        let f = &frame.0;
        let side = layout.side;
        let mut rows = [[0.0; 4]; super::ORIGINAL_ROWS];
        rows[0] = [side, side, f[0][0], crate::vibe::SCALE];
        rows[14] = layout.row();
        rows[2..8].copy_from_slice(&f[1..7]);
        for (row, r) in rows[8..11].iter_mut().zip(crate::vibe::ROTATION) {
            row[..3].copy_from_slice(&r);
        }
        rows[11] = f[7];
        rows[12] = f[8];
        rows[13][3] = f[0][1];
        rows
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn lazy_chunks_from_runtime() {
            let rt = r#"a.u=e=>73075===e?"static/chunks/4301d3d9-9da5d1d30782a331.js":79306===e?"static/chunks/"+e+"-7ed019c6b16eebaf.js":54683===e?"static/chunks/"+e+"-30a5d38b99e9c4c3.js":"static/chunks/"+(({2179:"f78cc817ad5b4f60",4246:"d5a7896b9cd3804f"})[e]||e)+".js",a.miniCssF=e=>"static/css/x.css""#;
            let c = super::lazy_chunks(rt);
            assert!(c.contains(&"static/chunks/4301d3d9-9da5d1d30782a331.js".to_string()));
            assert!(c.contains(&"static/chunks/79306-7ed019c6b16eebaf.js".to_string()));
            assert!(c.contains(&"static/chunks/54683-30a5d38b99e9c4c3.js".to_string()));
            assert!(c.contains(&"static/chunks/4246-d5a7896b9cd3804f.js".to_string()));
        }
    }
}
