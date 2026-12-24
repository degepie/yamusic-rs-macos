//! CoreAudio напрямую (macOS): свойства устройств и вывод звука без AudioUnit.
//! Первый AudioUnit в процессе ждёт системную службу со списком звуковых модулей, а та при запуске
//! проверяет старые модули для x86 — до четырёх секунд тишины после Play.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
    fill: Fill,
}

/// Поток устройства зовёт это за каждой порцией звука.
unsafe extern "C" fn render(_device: u32, _now: *const c_void, _input: *const c_void, _input_time: *const c_void, out: *mut Buffers, _out_time: *const c_void, data: *mut c_void) -> i32 {
    // SAFETY: `data` — `Callback` из `Stream::open`: живёт, пока процедура не снята с устройства, и зовётся
    // только из одного потока. Буферы и их размеры даёт CoreAudio на время вызова.
    unsafe {
        let callback = &mut *data.cast::<Callback>();
        let buffers = std::slice::from_raw_parts_mut(&raw mut (*out).first, (*out).count as usize);
        for (i, buffer) in buffers.iter_mut().enumerate() {
            if buffer.data.is_null() {
                continue;
            }
            let samples = std::slice::from_raw_parts_mut(buffer.data.cast::<f32>(), buffer.bytes as usize / 4);
            // Формат только что сменился: до переоткрытия лучше тишина, чем шум.
            if i == 0 && buffer.channels == callback.channels {
                (callback.fill)(samples);
            } else {
                samples.fill(0.0);
            }
        }
    }
    0
}

/// Выбран другой выход, у этого сменился формат или он пропал.
extern "C" fn moved(_object: u32, _count: u32, _addresses: *const Address, data: *mut c_void) -> i32 {
    // SAFETY: `data` — флаг из `Stream::open`, его ссылка отдана слушателю навсегда.
    unsafe { &*data.cast::<AtomicBool>() }.store(true, Ordering::Relaxed);
    0
}

/// Звук на выходе по умолчанию. За сменой выхода не следит сам: поднимает флаг, открывает заново движок.
pub struct Stream {
    device: u32,
    id: *mut c_void,
    callback: *mut Callback,
    moved: usize,
}

impl Stream {
    /// `start` получает частоту и число каналов и отдаёт то, что заполняет буферы. Поток ещё не запущен.
    pub fn open(flag: &Arc<AtomicBool>, start: impl FnOnce(u32, u16) -> Fill) -> Result<Stream, String> {
        // Слушаем до чтения свойств, чтобы не пропустить смену между ними. Слушателя могут звать и во время снятия,
        // поэтому его ссылка на флаг не освобождается: это несколько байт на открытие.
        let tag = Arc::into_raw(flag.clone()) as usize;
        listen(SYSTEM, &DEFAULT_OUTPUT, moved, tag);
        let mut stream = Stream { device: 0, id: std::ptr::null_mut(), callback: std::ptr::null_mut(), moved: tag };
        stream.device = default_output().ok_or("нет выхода по умолчанию")?;
        for address in [&FORMAT, &ALIVE] {
            listen(stream.device, address, moved, tag);
        }
        let format = get::<Format>(stream.device, &FORMAT).ok_or("формат не прочитан")?;
        if !format.plain() || streams(stream.device) != 1 {
            return Err("необычный формат".into());
        }
        let channels = u16::try_from(format.channels).map_err(|_| "слишком много каналов")?;
        stream.callback = Box::into_raw(Box::new(Callback { channels: format.channels, fill: start(format.sample_rate as u32, channels) }));
        // SAFETY: `callback` освобождается в `drop` после снятия процедуры.
        check(unsafe { AudioDeviceCreateIOProcID(stream.device, render, stream.callback.cast(), &mut stream.id) })?;
        Ok(stream)
    }

    pub fn play(&self) -> Result<(), String> {
        // SAFETY: процедура зарегистрирована в `open`.
        check(unsafe { AudioDeviceStart(self.device, self.id) })
    }

    pub fn pause(&self) -> Result<(), String> {
        // SAFETY: как в `play`.
        check(unsafe { AudioDeviceStop(self.device, self.id) })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unlisten(SYSTEM, &DEFAULT_OUTPUT, moved, self.moved);
        for address in [&FORMAT, &ALIVE] {
            unlisten(self.device, address, moved, self.moved);
        }
        // SAFETY: Stop из чужого потока дожидается идущего вызова, после Destroy новых не будет.
        unsafe {
            if !self.id.is_null() {
                AudioDeviceStop(self.device, self.id);
                AudioDeviceDestroyIOProcID(self.device, self.id);
            }
            if !self.callback.is_null() {
                drop(Box::from_raw(self.callback));
            }
        }
    }
}

/// Сколько у устройства выходных потоков.
fn streams(device: u32) -> usize {
    let mut size = 0;
    // SAFETY: пишется только размер.
    let status = unsafe { AudioObjectGetPropertyDataSize(device, &STREAMS, 0, std::ptr::null(), &mut size) };
    if status == 0 { size as usize / size_of::<u32>() } else { 0 }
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
