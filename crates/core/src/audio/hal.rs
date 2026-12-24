//! CoreAudio напрямую (macOS): свойства устройств и вывод звука без AudioUnit.
//! Первый AudioUnit в процессе ждёт системную службу со списком звуковых модулей, а та при запуске
//! проверяет старые модули для x86 — до четырёх секунд тишины после Play.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

#[repr(C)]
pub struct Address {
    pub selector: u32,
    pub scope: u32,
    pub element: u32,
}

pub type Listener = extern "C" fn(u32, u32, *const Address, *mut c_void) -> i32;

type IoProc = unsafe extern "C" fn(u32, *const c_void, *const c_void, *const c_void, *mut Buffers, *const c_void, *mut c_void) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
    fn AudioObjectSetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: u32, data: *const c_void) -> i32;
    fn AudioObjectAddPropertyListener(object: u32, address: *const Address, listener: Listener, data: *mut c_void) -> i32;
    fn AudioObjectRemovePropertyListener(object: u32, address: *const Address, listener: Listener, data: *mut c_void) -> i32;
    fn AudioDeviceCreateIOProcID(device: u32, proc: IoProc, data: *mut c_void, id: *mut *mut c_void) -> i32;
    fn AudioDeviceDestroyIOProcID(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceStart(device: u32, id: *mut c_void) -> i32;
    fn AudioDeviceStop(device: u32, id: *mut c_void) -> i32;
}

pub const fn code(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

pub const SYSTEM: u32 = 1;
pub const DEFAULT_OUTPUT: Address = Address { selector: code(b"dOut"), scope: code(b"glob"), element: 0 };
const FORMAT: Address = Address { selector: code(b"sfmt"), scope: code(b"outp"), element: 0 };
const STREAMS: Address = Address { selector: code(b"stm#"), scope: code(b"outp"), element: 0 };
const INPUTS: Address = Address { selector: code(b"stm#"), scope: code(b"inpt"), element: 0 };
const INPUT_USAGE: Address = Address { selector: code(b"suse"), scope: code(b"inpt"), element: 0 };
const RESTARTED: Address = Address { selector: code(b"srst"), scope: code(b"glob"), element: 0 };
const ALIVE: Address = Address { selector: code(b"livn"), scope: code(b"glob"), element: 0 };

/// `T` — ровно тот тип, что у свойства.
pub fn get<T: Default>(object: u32, address: &Address) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: буфер — живая переменная указанного размера, CoreAudio пишет не больше `size`.
    let status = unsafe { AudioObjectGetPropertyData(object, address, 0, std::ptr::null(), &mut size, (&raw mut value).cast()) };
    (status == 0 && size == size_of::<T>() as u32).then_some(value)
}

pub fn put<T>(object: u32, address: &Address, value: T) {
    // SAFETY: значение живёт до конца вызова, размер — его собственный.
    unsafe { AudioObjectSetPropertyData(object, address, 0, std::ptr::null(), size_of::<T>() as u32, (&raw const value).cast()) };
}

/// Слушать свойство. `tag` приходит слушателю как есть; снимается той же парой в [`unlisten`].
pub fn listen(object: u32, address: &Address, listener: Listener, tag: usize) {
    // SAFETY: слушатель — статическая функция, `tag` CoreAudio не разыменовывает.
    unsafe { AudioObjectAddPropertyListener(object, address, listener, tag as *mut c_void) };
}

pub fn unlisten(object: u32, address: &Address, listener: Listener, tag: usize) {
    // SAFETY: как в `listen`.
    unsafe { AudioObjectRemovePropertyListener(object, address, listener, tag as *mut c_void) };
}

pub fn default_output() -> Option<u32> {
    get::<u32>(SYSTEM, &DEFAULT_OUTPUT).filter(|d| *d != 0)
}

/// AudioStreamBasicDescription.
#[repr(C)]
#[derive(Default)]
struct Format {
    sample_rate: f64,
    id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

/// Флаги формата: f32, порядок байтов с конца, каналы в отдельных буферах.
const FLOAT: u32 = 1;
const BIG_ENDIAN: u32 = 1 << 1;
const PLANAR: u32 = 1 << 5;

impl Format {
    /// Обычный вид: каналы вперемешку, f32. Другой здесь не разбираем, его преобразует AudioUnit.
    fn plain(&self) -> bool {
        self.id == code(b"lpcm")
            && self.flags & (FLOAT | BIG_ENDIAN | PLANAR) == FLOAT
            && self.bits == 32
            && self.channels > 0
            && self.bytes_per_frame == self.channels * 4
            && self.sample_rate >= 1.0
    }
}

#[repr(C)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}

/// AudioBufferList: `count` буферов подряд, начиная с `first`.
#[repr(C)]
struct Buffers {
    count: u32,
    first: Buffer,
}

type Fill = Box<dyn FnMut(&mut [f32]) + Send>;

struct Callback {
    channels: u32,
    /// `None` — поток закрыт. Поток устройства берёт замок только `try_lock` и никогда не ждёт.
    fill: Mutex<Option<Fill>>,
    /// Сколько порций забрало устройство.
    calls: AtomicU32,
}

/// Поток устройства зовёт это за каждой порцией звука.
unsafe extern "C" fn render(_device: u32, _now: *const c_void, _input: *const c_void, _input_time: *const c_void, out: *mut Buffers, _out_time: *const c_void, data: *mut c_void) -> i32 {
    // SAFETY: `data` — `Callback` из `Stream::open`, его ссылка отдана навсегда. Буферы и их размеры даёт
    // CoreAudio на время вызова.
    unsafe {
        let callback = &*data.cast::<Callback>();
        let buffers = std::slice::from_raw_parts_mut(&raw mut (*out).first, (*out).count as usize);
        for (i, buffer) in buffers.iter_mut().enumerate() {
            if buffer.data.is_null() {
                continue;
            }
            let samples = std::slice::from_raw_parts_mut(buffer.data.cast::<f32>(), buffer.bytes as usize / 4);
            // Формат только что сменился: до переоткрытия лучше тишина, чем шум.
            if i == 0 && buffer.channels == callback.channels {
                if let Ok(Some(fill)) = callback.fill.try_lock().as_deref_mut().map(Option::as_mut) {
                    fill(samples);
                    callback.calls.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
            samples.fill(0.0);
        }
    }
    0
}

/// Выбран другой выход, у этого сменился формат или он пропал.
extern "C" fn moved_on(_object: u32, _count: u32, _addresses: *const Address, data: *mut c_void) -> i32 {
    // SAFETY: `data` — флаг из `Stream::open`, его ссылка отдана слушателю навсегда.
    unsafe { &*data.cast::<AtomicBool>() }.store(true, Ordering::Relaxed);
    0
}

/// Как часто поток-хозяин зовёт [`Stream::tend`], пока звук идёт.
pub const TEND: Duration = Duration::from_millis(100);
/// Сколько звука `tend` вычитывает за раз: командам `Sink` хватает, а трек, пока выход раскачивается, почти стоит.
const SIP: Duration = Duration::from_millis(10);
/// Устройство молчит столько — звук вычитывает `tend`. Медленному выходу (Bluetooth) хватает на раскачку.
const SILENT: Duration = Duration::from_secs(3);
/// А столько — выход сломан.
const DEAD: Duration = Duration::from_secs(10);

/// Что слушаем у системы: другой выход по умолчанию и перезапуск звуковой службы.
const SYSTEM_EVENTS: [&Address; 2] = [&DEFAULT_OUTPUT, &RESTARTED];
/// И у самого устройства.
const DEVICE_EVENTS: [&Address; 2] = [&FORMAT, &ALIVE];

/// Звук на выходе по умолчанию. За сменой выхода не следит сам: поднимает флаг, открывает заново движок.
pub struct Stream {
    device: u32,
    id: *mut c_void,
    callback: &'static Callback,
    moved: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    tag: usize,
    rate: u32,
    /// Последнее известное `calls` и когда оно менялось.
    seen: Cell<(u32, Instant)>,
}

impl Stream {
    /// `start` получает частоту и число каналов и отдаёт то, что заполняет буферы. Поток ещё не запущен.
    pub fn open(moved: &Arc<AtomicBool>, broken: &Arc<AtomicBool>, start: impl FnOnce(u32, u16) -> Fill) -> Result<Stream, String> {
        let device = default_output().ok_or("нет выхода по умолчанию")?;
        let format = get::<Format>(device, &FORMAT).ok_or("формат не прочитан")?;
        if !format.plain() || streams(device, &STREAMS) != Some(1) {
            return Err("необычный формат".into());
        }
        let (rate, channels) = (format.sample_rate as u32, u16::try_from(format.channels).map_err(|_| "слишком много каналов")?);
        // Слушателя и `render` система может звать и во время снятия, а обещания дождаться их нет: `Callback` и ссылка
        // на флаг не освобождаются. Это десятки байт на открытие, сам звук освобождает `drop`.
        let callback: &'static Callback = Box::leak(Box::new(Callback {
            channels: format.channels,
            fill: Mutex::new(Some(start(rate, channels))),
            calls: AtomicU32::new(0),
        }));
        let tag = Arc::into_raw(moved.clone()) as usize;
        let mut stream = Stream { device, id: std::ptr::null_mut(), callback, moved: moved.clone(), broken: broken.clone(), tag, rate, seen: Cell::new((0, Instant::now())) };
        SYSTEM_EVENTS.iter().for_each(|a| listen(SYSTEM, a, moved_on, tag));
        DEVICE_EVENTS.iter().for_each(|a| listen(device, a, moved_on, tag));
        // Сменились между чтением и подпиской: об этом уже не сообщат.
        let same = get::<Format>(device, &FORMAT).is_some_and(|f| f.sample_rate == format.sample_rate && f.channels == format.channels);
        if default_output() != Some(device) || !same {
            moved.store(true, Ordering::Relaxed);
        }
        // SAFETY: `callback` живёт до конца процесса.
        check(unsafe { AudioDeviceCreateIOProcID(device, render, std::ptr::from_ref(callback).cast_mut().cast(), &mut stream.id) })?;
        skip_input(device, stream.id)?;
        Ok(stream)
    }

    pub fn play(&self) -> Result<(), String> {
        // SAFETY: процедура зарегистрирована в `open`.
        let started = check(unsafe { AudioDeviceStart(self.device, self.id) });
        // Сам запуск может занять секунды: молчание считаем после него.
        self.seen.set((self.callback.calls.load(Ordering::Relaxed), Instant::now()));
        started
    }

    pub fn pause(&self) -> Result<(), String> {
        // SAFETY: как в `play`.
        check(unsafe { AudioDeviceStop(self.device, self.id) })
    }

    /// Устройство пропало и звук не забирает: вычитывать его самим, пока движок не откроет выход заново. Иначе
    /// `Sink::clear` и `try_seek` ждали бы колбэка вечно, и движок вместе с ними.
    pub fn tend(&self) {
        let calls = self.callback.calls.load(Ordering::Relaxed);
        let (seen, at) = self.seen.get();
        if calls != seen {
            self.seen.set((calls, Instant::now()));
            return;
        }
        if at.elapsed() < SILENT && !self.moved.load(Ordering::Relaxed) {
            return;
        }
        if at.elapsed() > DEAD {
            self.broken.store(true, Ordering::Relaxed);
        }
        let mut fill = match self.callback.fill.try_lock() {
            Ok(fill) => fill,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // Колбэк работает, просто ждёт докачки трека.
            Err(TryLockError::WouldBlock) => return self.seen.set((calls, Instant::now())),
        };
        if let Some(fill) = fill.as_mut() {
            let frames = self.rate as usize * SIP.as_millis() as usize / 1000;
            fill(&mut vec![0.0; frames * self.callback.channels as usize]);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        SYSTEM_EVENTS.iter().for_each(|a| unlisten(SYSTEM, a, moved_on, self.tag));
        DEVICE_EVENTS.iter().for_each(|a| unlisten(self.device, a, moved_on, self.tag));
        if !self.id.is_null() {
            // SAFETY: процедура зарегистрирована в `open` и снимается один раз.
            unsafe {
                AudioDeviceStop(self.device, self.id);
                AudioDeviceDestroyIOProcID(self.device, self.id);
            }
        }
        let fill = self.callback.fill.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(fill);
    }
}

/// Процедура подписана и на вход устройства: у гарнитуры это включило бы микрофон и запрос доступа к нему.
fn skip_input(device: u32, id: *mut c_void) -> Result<(), String> {
    let inputs = streams(device, &INPUTS).ok_or("входы не прочитаны")?;
    if inputs == 0 {
        return Ok(());
    }
    // AudioHardwareIOProcStreamUsage: указатель процедуры, число потоков и по u32 на поток, все нули.
    let size = 12 + 4 * inputs;
    let mut usage = vec![0u64; size.div_ceil(8)];
    usage[0] = id as u64;
    usage[1] = u64::from((inputs as u32).to_le());
    // SAFETY: буфер не короче `size` и выровнен под указатель.
    check(unsafe { AudioObjectSetPropertyData(device, &INPUT_USAGE, 0, std::ptr::null(), size as u32, usage.as_ptr().cast()) })
}

/// Сколько у устройства потоков: выходных или входных.
fn streams(device: u32, address: &Address) -> Option<usize> {
    let mut size = 0;
    // SAFETY: пишется только размер.
    let status = unsafe { AudioObjectGetPropertyDataSize(device, address, 0, std::ptr::null(), &mut size) };
    (status == 0).then_some(size as usize / size_of::<u32>())
}

fn check(status: i32) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("CoreAudio {status}")) }
}

#[cfg(test)]
#[test]
fn only_plain_float_is_taken() {
    let plain = || Format { sample_rate: 48_000.0, id: code(b"lpcm"), flags: 9, bytes_per_frame: 8, channels: 2, bits: 32, ..Default::default() };
    assert_eq!(size_of::<Format>(), 40);
    assert!(plain().plain());
    assert!(!Format { flags: 9 | PLANAR, bytes_per_frame: 4, ..plain() }.plain());
    assert!(!Format { flags: 12, bits: 16, bytes_per_frame: 4, ..plain() }.plain());
    assert!(!Format { channels: 0, bytes_per_frame: 0, ..plain() }.plain());
}

/// Живой выход, вслух ничего не играет: `cargo test -p yamusic-core hal_output -- --ignored`.
#[cfg(test)]
#[test]
#[ignore = "нужен звуковой выход"]
fn hal_output_plays_and_never_hangs() {
    use rodio::source::Zero;
    use std::sync::mpsc;
    let out = crate::audio::output::PendingOutput::start(|| crate::audio::output::Output::open_hal().map_err(|e| panic!("{e}"))).wait().unwrap().0;
    let sink = out.sink();
    sink.append(Zero::<f32>::new(2, 48_000));
    std::thread::sleep(Duration::from_millis(500));
    assert!(sink.get_pos() > Duration::from_millis(200), "{:?}", sink.get_pos());
    // Остановленное железо — как пропавшее: `clear` должен дождаться `tend`.
    let flag = Arc::new(AtomicBool::new(false));
    let mut mixer = None;
    let stream = Stream::open(&flag, &Arc::default(), |rate, channels| {
        let (control, mut source) = rodio::dynamic_mixer::mixer::<f32>(channels, rate);
        mixer = Some(control);
        Box::new(move |data| data.iter_mut().for_each(|d| *d = source.next().unwrap_or(0.0)))
    })
    .unwrap();
    let (dead, queue) = rodio::Sink::new_idle();
    mixer.unwrap().add(queue);
    dead.append(Zero::<f32>::new(2, 48_000));
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        dead.clear();
        let _ = done.send(());
    });
    flag.store(true, Ordering::Relaxed);
    for _ in 0..20 {
        stream.tend();
        if finished.recv_timeout(Duration::from_millis(50)).is_ok() {
            return;
        }
    }
    panic!("clear завис");
}
