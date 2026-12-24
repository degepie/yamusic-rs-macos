//! Звуковой выход: поток cpal с микшером rodio, который замечает поломку потока.

use crate::config::log;
use rodio::cpal::traits::{DeviceTrait, StreamTrait};
use rodio::cpal::{self, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use rodio::dynamic_mixer::{self, DynamicMixer, DynamicMixerController};
use rodio::{Sink, StreamError};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Сколько последних сэмплов помнит [`Tap`]: окно анализатора пятна «Моей волны»
/// (`analyser.fftSize = 32` у оригинала).
pub const TAP_LEN: usize = 32;

/// Последние сэмплы, ушедшие в звуковую карту, сведённые в моно: по ним пятно «Моей волны»
/// откликается на музыку. У оригинала анализатор стоит в конце цепочки деки, после громкости
/// и кроссфейда (`gainNode → analyser → destination`), — здесь это выход микшера. Звуковой
/// поток пишет только атомики и только пока кто-то слушает.
pub struct Tap {
    on: AtomicBool,
    ring: [AtomicU32; TAP_LEN],
    pos: AtomicUsize,
    /// Сколько раз звуковой поток писал: не растёт — звук не идёт и в кольце старые сэмплы.
    writes: AtomicU32,
    rate: AtomicU32,
}

pub static TAP: Tap = Tap {
    on: AtomicBool::new(false),
    ring: [const { AtomicU32::new(0) }; TAP_LEN],
    pos: AtomicUsize::new(0),
    writes: AtomicU32::new(0),
    rate: AtomicU32::new(44_100),
};

// Слушает только пятно на ПК, на Android его нет.
#[cfg_attr(target_os = "android", allow(dead_code))]
impl Tap {
    pub fn listen(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// Счётчик записей, последние сэмплы от старых к новым и частота выхода.
    pub fn snapshot(&self) -> (u32, [f32; TAP_LEN], u32) {
        let pos = self.pos.load(Ordering::Relaxed);
        let samples = std::array::from_fn(|i| f32::from_bits(self.ring[(pos + i) % TAP_LEN].load(Ordering::Relaxed)));
        (self.writes.load(Ordering::Relaxed), samples, self.rate.load(Ordering::Relaxed))
    }
}

/// С этого модуля пик закругляется: −1 дБ. Ниже сэмпл идёт как есть, громкость записи не падает.
const PEAK_KNEE: f32 = 0.8912509;

/// Громкая запись уже сидит на полной шкале, а sinc на таких пиках даёт выброс выше 1.
/// Перевод в i16 (`s * 32768`) прижимает всё, что вышло за шкалу, к одному краю: на бочке
/// и шипящих это плоский срез. Здесь та же гладкая кривая, что у эквалайзера: в колене
/// производная равна единице, дальше кривая подходит к ±1 и до края не доходит.
fn hold_peak(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= PEAK_KNEE {
        return sample;
    }
    let rise = (1.0 - PEAK_KNEE) * ((magnitude - PEAK_KNEE) / (1.0 - PEAK_KNEE)).tanh();
    (PEAK_KNEE + rise).copysign(sample)
}

/// Заполнить буфер звуковой карты из микшера. Пока отвод слушают, последние `TAP_LEN` кадров
/// буфера (среднее по каналам, как сводит в моно анализатор) уходят в [`TAP`].
fn fill<T: SizedSample + FromSample<f32>>(data: &mut [T], mixer: &mut DynamicMixer<f32>, channels: usize) {
    if !TAP.on.load(Ordering::Relaxed) {
        data.iter_mut().for_each(|d| *d = T::from_sample(hold_peak(mixer.next().unwrap_or(0.0))));
        return;
    }
    let from = (data.len() / channels).saturating_sub(TAP_LEN);
    let mut pos = TAP.pos.load(Ordering::Relaxed);
    for (i, frame) in data.chunks_mut(channels).enumerate() {
        let mut sum = 0.0;
        for d in frame {
            let s = hold_peak(mixer.next().unwrap_or(0.0));
            sum += s;
            *d = T::from_sample(s);
        }
        if i >= from {
            TAP.ring[pos].store((sum / channels as f32).to_bits(), Ordering::Relaxed);
            pos = (pos + 1) % TAP_LEN;
        }
    }
    TAP.pos.store(pos, Ordering::Relaxed);
    TAP.writes.fetch_add(1, Ordering::Relaxed);
}

enum Stream {
    Cpal(cpal::Stream),
    #[cfg(target_os = "macos")]
    Hal(super::hal::Stream),
}

impl Stream {
    fn play(&self) -> Result<(), String> {
        match self {
            Stream::Cpal(s) => s.play().map_err(|e| e.to_string()),
            #[cfg(target_os = "macos")]
            Stream::Hal(s) => s.play(),
        }
    }

    fn pause(&self) -> Result<(), String> {
        match self {
            Stream::Cpal(s) => s.pause().map_err(|e| e.to_string()),
            #[cfg(target_os = "macos")]
            Stream::Hal(s) => s.pause(),
        }
    }

    /// Следующая команда хозяину потока; `None` — хэндл отпущен. Пока звук идёт, прямой выход macOS просит присмотра.
    fn next(&self, commands: &Receiver<Ctl>, _playing: bool) -> Option<Ctl> {
        #[cfg(target_os = "macos")]
        if let (Stream::Hal(s), true) = (self, _playing) {
            loop {
                match commands.recv_timeout(super::hal::TEND) {
                    Err(mpsc::RecvTimeoutError::Timeout) => s.tend(),
                    other => return other.ok(),
                }
            }
        }
        commands.recv().ok()
    }
}

pub struct Output {
    stream: Stream,
    mixer: Arc<DynamicMixerController<f32>>,
    sample_rate: u32,
    broken: Arc<AtomicBool>,
    moved: Arc<AtomicBool>,
}

/// Частота, на которой микширует само устройство. 0 — открывать так, как выбрал cpal.
static DEVICE_RATE: AtomicU32 = AtomicU32::new(0);

/// На Android cpal выбирает 44,1 кГц, потому что эта частота есть в списке. Файл тоже
/// 44,1 кГц, оконный sinc видит равные частоты и не работает, а микшер телефона
/// (обычно 48 кГц) пересчитывает поток своим быстрым ресемплером. Сюда кладётся
/// `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE`, и выход открывается на ней.
pub fn set_device_rate(rate: u32) {
    DEVICE_RATE.store(rate, Ordering::Relaxed);
}

impl Output {
    /// Поток с настройками устройства по умолчанию, а если не открылся, с любыми поддерживаемыми.
    /// Если задана [`set_device_rate`], сначала пробуем именно её: стерео i16, затем f32.
    pub fn open(dev: &cpal::Device) -> Result<Output, StreamError> {
        let wanted = DEVICE_RATE.load(Ordering::Relaxed);
        if wanted > 0 {
            match dev.supported_output_configs() {
                Ok(configs) => {
                    if let Some(config) = pick_output_config(configs, wanted) {
                        let (channels, format) = (config.channels(), config.sample_format());
                        match Output::open_with(dev, config) {
                            Ok(out) => {
                                log(format!("аудиовыход: {wanted} Гц, {channels} каналов, {format:?}"));
                                return Ok(out);
                            }
                            Err(e) => log(format!("аудиовыход: {wanted} Гц не открылся: {e}")),
                        }
                    } else {
                        log(format!("аудиовыход: {wanted} Гц нет среди поддерживаемых"));
                    }
                }
                Err(e) => log(format!("аудиовыход: не прочитать форматы: {e}")),
            }
        }
        let default = dev.default_output_config().map_err(StreamError::DefaultStreamConfigError)
            .and_then(|config| Output::open_with(dev, config));
        default.or_else(|e| {
            dev.supported_output_configs()
                .map_err(StreamError::SupportedStreamConfigsError)?
                .flat_map(fallback_formats)
                .find_map(|config| Output::open_with(dev, config).ok())
                .ok_or(e)
        })
    }

    pub fn open_with(dev: &cpal::Device, config: SupportedStreamConfig) -> Result<Output, StreamError> {
        let cfg = config.config();
        let sample_rate = cfg.sample_rate.0;
        let (mixer, out) = dynamic_mixer::mixer::<f32>(cfg.channels, sample_rate);
        let broken = Arc::new(AtomicBool::new(false));
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(dev, &cfg, out, &broken),
            SampleFormat::F64 => build::<f64>(dev, &cfg, out, &broken),
            SampleFormat::I8 => build::<i8>(dev, &cfg, out, &broken),
            SampleFormat::I16 => build::<i16>(dev, &cfg, out, &broken),
            SampleFormat::I32 => build::<i32>(dev, &cfg, out, &broken),
            SampleFormat::I64 => build::<i64>(dev, &cfg, out, &broken),
            SampleFormat::U8 => build::<u8>(dev, &cfg, out, &broken),
            SampleFormat::U16 => build::<u16>(dev, &cfg, out, &broken),
            SampleFormat::U32 => build::<u32>(dev, &cfg, out, &broken),
            SampleFormat::U64 => build::<u64>(dev, &cfg, out, &broken),
            _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
        }
        .map_err(StreamError::BuildStreamError)?;
        stream.play().map_err(StreamError::PlayStreamError)?;
        TAP.rate.store(sample_rate, Ordering::Relaxed);
        Ok(Output { stream: Stream::Cpal(stream), mixer, sample_rate, broken, moved: Arc::default() })
    }

    /// Выход macOS по умолчанию без AudioUnit (почему — в `hal`).
    #[cfg(target_os = "macos")]
    pub fn open_hal() -> Result<Output, String> {
        let (moved, broken) = (Arc::default(), Arc::default());
        let mut opened = None;
        let stream = super::hal::Stream::open(&moved, &broken, |rate, channels| {
            let (mixer, mut out) = dynamic_mixer::mixer::<f32>(channels.max(2), rate);
            opened = Some((mixer, rate));
            if channels > 1 {
                return Box::new(move |data| fill(data, &mut out, channels as usize));
            }
            // Гарнитура при звонке становится моно, а rodio при сведении выбросил бы правый канал.
            let mut stereo = Vec::new();
            Box::new(move |data| {
                stereo.resize(data.len() * 2, 0.0);
                fill(&mut stereo, &mut out, 2);
                for (d, s) in data.iter_mut().zip(stereo.as_chunks::<2>().0) {
                    *d = (s[0] + s[1]) / 2.0;
                }
            })
        })?;
        stream.play()?;
        let (mixer, sample_rate) = opened.ok_or("поток не создан")?;
        TAP.rate.store(sample_rate, Ordering::Relaxed);
        Ok(Output { stream: Stream::Hal(stream), mixer, sample_rate, broken, moved })
    }

    /// Оставить выход на этом потоке (Android): хэндл просто держит [`Output`].
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn into_handle(self) -> OutputHandle {
        OutputHandle {
            mixer: self.mixer.clone(),
            sample_rate: self.sample_rate,
            broken: self.broken.clone(),
            moved: self.moved.clone(),
            keep: Keep::Local(self),
        }
    }
}

/// Выход, который можно передавать между потоками. Поток cpal (`!Send`) остаётся там, где открыт,
/// а наружу идут только микшер и флаг поломки; закрывается поток вместе с хэндлом.
pub struct OutputHandle {
    mixer: Arc<DynamicMixerController<f32>>,
    sample_rate: u32,
    broken: Arc<AtomicBool>,
    moved: Arc<AtomicBool>,
    keep: Keep,
}

enum Keep {
    /// Поток cpal лежит в самом хэндле (тот же поток, что открыл).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Local(#[allow(dead_code)] Output),
    /// Поток cpal держит вспомогательный поток: он закрывает его, когда `ctl` отпущен.
    Thread { ctl: Option<Sender<Ctl>>, join: Option<JoinHandle<()>> },
}

/// Команда вспомогательному потоку.
enum Ctl {
    Pause,
    /// Запустить снова; в ответ — вышло ли.
    Play(Sender<bool>),
}

/// Столько поток ещё играет перед остановкой: колбэк успевает выбросить из микшера источник отпущенного `Sink`,
/// иначе скачанный трек лежал бы в памяти до следующего запуска.
const DRAIN: Duration = Duration::from_millis(100);

impl OutputHandle {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Новый Sink на этом выходе.
    pub fn sink(&self) -> Sink {
        let (sink, queue) = Sink::new_idle();
        self.mixer.add(queue);
        sink
    }

    /// Остановить поток, не закрывая устройство: пока он идёт, macOS тратит процессор и не даёт компьютеру заснуть.
    /// Все `Sink` этого выхода должны быть уже отпущены: их `clear` и `try_seek` ждут колбэка, а его не будет.
    pub fn pause(&self) {
        if let Keep::Thread { ctl: Some(ctl), .. } = &self.keep {
            let _ = ctl.send(Ctl::Pause);
        }
    }

    /// Запустить остановленный поток; `false` — выход пора открывать заново.
    pub fn play(&self) -> bool {
        let Keep::Thread { ctl: Some(ctl), .. } = &self.keep else { return true };
        // Выход сменился за время паузы: старый не запускаем даже на миг.
        if self.broken() || self.moved() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        ctl.send(Ctl::Play(tx)).is_ok() && rx.recv().unwrap_or(false) && !self.broken() && !self.moved()
    }

    /// Поток сообщил об ошибке и больше не надёжен.
    pub fn broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Система выбрала другой выход или сменила его формат: пора открыть заново. Только macOS без AudioUnit.
    pub fn moved(&self) -> bool {
        self.moved.load(Ordering::Relaxed)
    }
}

impl Drop for OutputHandle {
    fn drop(&mut self) {
        // Устройство должно быть закрыто до возврата: следом может идти повторное открытие.
        if let Keep::Thread { ctl, join } = &mut self.keep {
            drop(ctl.take());
            if let Some(join) = join.take() {
                let _ = join.join();
            }
        }
    }
}

/// То, что вспомогательный поток отдаёт движку, пока сам держит `cpal::Stream`.
struct Opened {
    mixer: Arc<DynamicMixerController<f32>>,
    sample_rate: u32,
    broken: Arc<AtomicBool>,
    moved: Arc<AtomicBool>,
    ctl: Sender<Ctl>,
    took: Duration,
}

/// Выход, который открывается во вспомогательном потоке.
pub struct PendingOutput {
    rx: Receiver<Result<Opened, String>>,
    join: JoinHandle<()>,
}

impl PendingOutput {
    /// Открыть выход в отдельном потоке и сразу вернуться.
    pub fn start(open: fn() -> Result<Output, StreamError>) -> PendingOutput {
        let (tx, rx) = mpsc::channel();
        let join = thread::Builder::new()
            .name("audio-open".into())
            .spawn(move || {
                let at = Instant::now();
                match open() {
                    Ok(out) => {
                        let (ctl, commands) = mpsc::channel();
                        let opened = Opened { mixer: out.mixer.clone(), sample_rate: out.sample_rate, broken: out.broken.clone(), moved: out.moved.clone(), ctl, took: at.elapsed() };
                        if tx.send(Ok(opened)).is_err() {
                            return;
                        }
                        // Поток живёт, пока жив хэндл: цикл кончится, когда отправитель отпущен.
                        let mut playing = true;
                        while let Some(command) = out.stream.next(&commands, playing) {
                            playing = matches!(command, Ctl::Play(_));
                            match command {
                                Ctl::Pause => {
                                    thread::sleep(DRAIN);
                                    if let Err(e) = out.stream.pause() {
                                        log(format!("аудиовыход: не остановился: {e}"));
                                    }
                                }
                                Ctl::Play(done) => {
                                    let played = out.stream.play();
                                    if let Err(e) = &played {
                                        log(format!("аудиовыход: не запустился: {e}"));
                                    }
                                    let _ = done.send(played.is_ok());
                                }
                            }
                        }
                        drop(out);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                    }
                }
            })
            .expect("audio-open thread");
        PendingOutput { rx, join }
    }

    /// Дождаться открытия: хэндл и сколько реально длилось открытие.
    pub fn wait(self) -> Result<(OutputHandle, Duration), String> {
        match self.rx.recv() {
            Ok(Ok(o)) => Ok((
                OutputHandle {
                    mixer: o.mixer,
                    sample_rate: o.sample_rate,
                    broken: o.broken,
                    moved: o.moved,
                    keep: Keep::Thread { ctl: Some(o.ctl), join: Some(self.join) },
                },
                o.took,
            )),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("поток открытия завершился без ответа".into()),
        }
    }
}

/// Стоит ли писать в лог, что движок ждал устройство.
pub fn waited_worth_logging(waited: Duration) -> bool {
    waited >= Duration::from_millis(5)
}

fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    mut mixer: DynamicMixer<f32>,
    broken: &Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let broken = broken.clone();
    let channels = cfg.channels.max(1) as usize;
    dev.build_output_stream::<T, _, _>(
        cfg,
        move |data, _| fill(data, &mut mixer, channels),
        // ALSA на POLLERR зовёт сюда без паузы, пока поток жив (#82): пишем только первую ошибку.
        move |e| {
            if !broken.swap(true, Ordering::Relaxed) {
                log(format!("аудиовыход: {e}"));
            }
        },
        None,
    )
}

/// Стерео важнее моно. На телефоне i16 важнее f32: дробный формат часть аппаратов
/// проводит через свой лимитер, и громкость скачет на пиках.
fn pick_output_config(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    rate: u32,
) -> Option<SupportedStreamConfig> {
    let wanted = cpal::SampleRate(rate);
    let mut best: Option<(u8, SupportedStreamConfig)> = None;
    for config in configs {
        if config.min_sample_rate() > wanted || wanted > config.max_sample_rate() {
            continue;
        }
        let rank = match (config.channels() >= 2, config.sample_format()) {
            (true, SampleFormat::I16) => 0,
            (true, SampleFormat::F32) => 1,
            (false, SampleFormat::I16) => 2,
            (false, SampleFormat::F32) => 3,
            (true, _) => 4,
            (false, _) => 5,
        };
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, config.with_sample_rate(wanted)));
        }
    }
    best.map(|(_, config)| config)
}

/// Максимум, распространённые частоты и минимум, без повторов на границах.
fn fallback_formats(config: cpal::SupportedStreamConfigRange) -> impl Iterator<Item = SupportedStreamConfig> {
    let min = config.min_sample_rate();
    let max = config.max_sample_rate();
    let cd = cpal::SampleRate(44_100);
    let studio = cpal::SampleRate(48_000);
    [
        Some(max),
        (min < cd && cd < max).then_some(cd),
        (min < studio && studio < max).then_some(studio),
        (min != max).then_some(min),
    ].into_iter().flatten().map(move |rate| config.with_sample_rate(rate))
}

#[cfg(test)]
#[test]
fn output_rate_fallback_keeps_cd_rate_and_lower_bound() {
    let rates = |min, max| {
        let range = cpal::SupportedStreamConfigRange::new(2, cpal::SampleRate(min), cpal::SampleRate(max),
            cpal::SupportedBufferSize::Unknown, SampleFormat::F32);
        fallback_formats(range).map(|cfg| cfg.sample_rate().0).collect::<Vec<_>>()
    };
    assert_eq!(rates(32_000, 192_000), [192_000, 44_100, 48_000, 32_000]);
    assert_eq!(rates(44_100, 48_000), [48_000, 44_100]);
    assert_eq!(rates(48_000, 48_000), [48_000]);
}

#[cfg(test)]
#[test]
fn device_rate_is_stereo_i16_not_the_cd_rate_cpal_would_pick() {
    let rate = |channels, hz, format| {
        cpal::SupportedStreamConfigRange::new(
            channels,
            cpal::SampleRate(hz),
            cpal::SampleRate(hz),
            cpal::SupportedBufferSize::Unknown,
            format,
        )
    };
    // Так cpal на Android перечисляет выход: каждая частота отдельно, i16 и f32, моно и стерео.
    let configs = [44_100, 48_000].into_iter().flat_map(|hz| {
        [SampleFormat::I16, SampleFormat::F32].into_iter().flat_map(move |format| {
            [rate(1, hz, format), rate(2, hz, format)]
        })
    });
    let picked = pick_output_config(configs, 48_000).expect("48 кГц есть");
    assert_eq!(picked.sample_rate().0, 48_000);
    assert_eq!(picked.channels(), 2);
    assert_eq!(picked.sample_format(), SampleFormat::I16);

    let only_cd = [rate(2, 44_100, SampleFormat::F32)];
    assert!(pick_output_config(only_cd, 48_000).is_none());
}

#[cfg(test)]
#[test]
fn peak_hold_rounds_overs_instead_of_sitting_on_the_i16_rail() {
    assert_eq!(hold_peak(0.5), 0.5);
    assert_eq!(hold_peak(-0.5), -0.5);
    assert_eq!(hold_peak(PEAK_KNEE), PEAK_KNEE);
    let full = hold_peak(1.0);
    let over = hold_peak(1.2);
    assert!(full < 1.0 && over < 1.0 && over > full, "{full} {over}");
    // Жёсткий срез дал бы 32767 и на 1,0, и на выбросе. Закругление оставляет разницу.
    let sample = |s: f32| (hold_peak(s) * 32768.0) as i16;
    assert!(sample(1.0) < sample(1.2));
    assert_eq!(sample(-1.2), -sample(1.2));
}

#[cfg(test)]
#[test]
fn short_waits_are_not_logged() {
    assert!(!waited_worth_logging(Duration::from_millis(4)));
    assert!(waited_worth_logging(Duration::from_millis(5)));
}
