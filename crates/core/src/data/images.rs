//! Фоновая загрузка и декодирование обложек в RGBA без привязки к UI-фреймворку.
//! Последний запрос обслуживается первым — при прокрутке видимые обложки приходят раньше.

use crate::config::log;
use reqwest::blocking::Client;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const WORKERS: usize = 4;
/// Сколько запросов `Ask::Shown` ждёт в очереди: при быстрой прокрутке старые снимаются.
const QUEUED: usize = 128;

/// Декодированное изображение в RGBA8.
pub struct RgbaImage {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Когда запрос можно снять с очереди.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ask {
    Never,
    /// При уходе со страницы.
    Page,
    /// И при прокрутке: строка спросит обложку снова, когда вернётся на экран.
    Shown,
}

/// (ключ `url#px`, размер, когда снимать)
type Queue = Arc<(Mutex<Vec<(String, u32, Ask)>>, Condvar)>;
type OnDone = Arc<dyn Fn(String, Option<RgbaImage>) + Send + Sync>;

/// Декодировать картинку и уменьшить так, чтобы большая сторона не превышала `px`.
pub fn decode(bytes: &[u8], px: u32) -> Option<RgbaImage> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (mut width, mut height) = img.dimensions();
    if width <= px && height <= px {
        return Some(RgbaImage { pixels: img.into_raw(), width, height });
    }
    (width, height) = if width >= height {
        (px, (px as u64 * height as u64 / width as u64).max(1) as u32)
    } else {
        ((px as u64 * width as u64 / height as u64).max(1) as u32, px)
    };
    Some(RgbaImage { pixels: shrink(&img, width, height), width, height })
}

/// Веса треугольного фильтра для точки `out` при уменьшении `len` → `new_len`: кладёт их в `ws`,
/// возвращает первый исходный отсчёт. Центры и веса — как у `image::imageops::resize` с Triangle.
fn weights(out: u32, len: u32, new_len: u32, ws: &mut Vec<f32>) -> usize {
    let ratio = len as f32 / new_len as f32;
    let support = ratio.max(1.0);
    let center = (out as f32 + 0.5) * ratio;
    let left = ((center - support).floor() as i64).clamp(0, len as i64 - 1);
    let right = ((center + support).ceil() as i64).clamp(left + 1, len as i64);
    ws.clear();
    ws.extend((left..right).map(|i| (1.0 - ((i as f32 - (center - 0.5)) / support).abs()).max(0.0)));
    let sum: f32 = ws.iter().sum();
    ws.iter_mut().for_each(|w| *w /= sum);
    left as usize
}

/// Уменьшить построчно: в памяти, кроме исходника и результата, только окно строк, ужатых по горизонтали.
/// Альфа не домножается, как и в `imageops::resize`.
fn shrink(src: &image::RgbaImage, new_width: u32, new_height: u32) -> Vec<u8> {
    let (width, height) = src.dimensions();
    let row_len = new_width as usize * 4;
    let mut out = Vec::with_capacity(row_len * new_height as usize);
    if width == 0 || height == 0 {
        out.resize(row_len * new_height as usize, 0);
        return out;
    }
    let cols: Vec<(usize, Vec<f32>)> = (0..new_width)
        .map(|x| {
            let mut ws = Vec::new();
            (weights(x, width, new_width, &mut ws), ws)
        })
        .collect();
    // Кольцо строк: строка `y` исходника лежит в ячейке `y % cap`.
    let cap = ((2.0 * height as f32 / new_height as f32).ceil() as usize).saturating_add(2).min(height as usize);
    let mut ring = vec![0.0f32; cap * row_len];
    let mut acc = vec![0.0f32; row_len];
    let mut ws = Vec::new();
    let mut next = 0;
    for y in 0..new_height {
        let top = weights(y, height, new_height, &mut ws);
        while next < top + ws.len() {
            let row = &src.as_raw()[next * width as usize * 4..][..width as usize * 4];
            let small = &mut ring[next % cap * row_len..][..row_len];
            for (px, (left, ws)) in small.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
                let mut sum = [0.0f32; 4];
                for (p, w) in row[left * 4..].as_chunks::<4>().0.iter().zip(ws) {
                    for c in 0..4 {
                        sum[c] += p[c] as f32 * w;
                    }
                }
                *px = sum;
            }
            next += 1;
        }
        acc.fill(0.0);
        for (i, w) in ws.iter().enumerate() {
            let row = &ring[(top + i) % cap * row_len..][..row_len];
            for (a, v) in acc.iter_mut().zip(row) {
                *a += v * w;
            }
        }
        out.extend(acc.iter().map(|v| v.round() as u8));
    }
    out
}

fn worker(http: Client, queue: Queue, on_done: OnDone) {
    loop {
        let (key, px) = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().unwrap();
            while q.is_empty() {
                q = cv.wait(q).unwrap();
            }
            let (key, px, _) = q.pop().unwrap();
            (key, px)
        };
        let src = key.rsplit_once('#').map_or(key.as_str(), |(u, _)| u);
        let cache = super::disk_cache::DiskCache::global();
        let img = match cache.and_then(|c| c.get(src)).and_then(|b| decode(&b, px)) {
            Some(img) => Some(img),
            None => http
                .get(src)
                .timeout(Duration::from_secs(30))
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.bytes())
                .map_err(|e| log(format!("обложка {key}: {}", crate::config::chain(&e))))
                .ok()
                .and_then(|b| {
                    let img = decode(&b, px)?;
                    // Кэшируем только то, что декодировалось.
                    if let Some(c) = cache {
                        c.put(src, &b);
                    }
                    Some(img)
                }),
        };
        on_done(key, img);
    }
}

/// Фоновый пул загрузки и декодирования обложек.
#[derive(Clone)]
pub struct Loader {
    queue: Queue,
}

impl Loader {
    /// Запустить пул воркеров; `on_done` вызывается из рабочего потока.
    pub fn new(on_done: impl Fn(String, Option<RgbaImage>) + Send + Sync + 'static) -> Loader {
        let http = crate::net::http();
        let queue: Queue = Default::default();
        let on_done: OnDone = Arc::new(on_done);
        for i in 0..WORKERS {
            let (http, queue, on_done) = (http.clone(), queue.clone(), on_done.clone());
            std::thread::Builder::new()
                .name(format!("img{i}"))
                .spawn(move || worker(http, queue, on_done))
                .expect("img thread");
        }
        Loader { queue }
    }

    /// Поставить запрос в очередь; возвращает снятый ключ `Ask::Shown`, если очередь переполнена.
    pub fn enqueue(&self, key: String, px: u32, ask: Ask) -> Option<String> {
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap();
        q.push((key, px, ask));
        let full = q.iter().filter(|e| e.2 == Ask::Shown).count() > QUEUED;
        let old = if full { q.iter().position(|e| e.2 == Ask::Shown).map(|i| q.remove(i).0) } else { None };
        drop(q);
        cv.notify_one();
        old
    }

    /// Поднять приоритет уже стоящего в очереди запроса.
    pub fn promote(&self, key: &str, ask: Ask) {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if let Some(e) = q.iter_mut().find(|e| e.0 == key) {
            e.2 = e.2.min(ask);
        }
    }

    /// Снять из очереди отменяемые запросы и вернуть их ключи.
    pub fn cancel_pending(&self) -> Vec<String> {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let dropped: Vec<String> = q.iter().filter(|e| e.2 != Ask::Never).map(|e| e.0.clone()).collect();
        q.retain(|e| e.2 == Ask::Never);
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Псевдослучайная картинка с альфой (xorshift).
    fn noise(width: u32, height: u32) -> image::RgbaImage {
        let mut s = 0x9e37_79b9u32;
        image::RgbaImage::from_fn(width, height, |_, _| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            image::Rgba(s.to_le_bytes())
        })
    }

    #[test]
    fn decode_shrinks_like_imageops() {
        // (ширина, высота, px, ожидаемый размер)
        for (w, h, px, size) in [
            (1600, 1280, 1000, (1000, 800)),
            (1000, 1000, 800, (800, 800)),
            (640, 480, 200, (200, 150)),
            (2000, 30, 300, (300, 4)),
            (30, 2000, 300, (4, 300)),
            (500, 1, 100, (100, 1)),
            (1, 500, 100, (1, 100)),
            (3, 2, 1, (1, 1)),
            (64, 48, 64, (64, 48)),
        ] {
            let src = noise(w, h);
            let mut png = std::io::Cursor::new(Vec::new());
            src.write_to(&mut png, image::ImageFormat::Png).unwrap();
            let got = decode(png.get_ref(), px).unwrap();
            assert_eq!((got.width, got.height), size, "{w}x{h} → {px}");
            let want = image::imageops::resize(&src, size.0, size.1, image::imageops::FilterType::Triangle);
            assert_eq!(got.pixels.len(), want.as_raw().len());
            let diff = got.pixels.iter().zip(want.as_raw()).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(diff <= Some(1), "{w}x{h} → {px}: расхождение {diff:?}");
        }
    }
}
