//! Аудиовыход движка: устройство, громкость, кроссфейд, зависания и восстановление.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rodio::{Sink, Source as _};

use crate::audio::ahead::Ahead;
use crate::audio::decode::Decoded;
use crate::audio::eq::Eq;
use crate::audio::fade::Fade;
use crate::audio::output::{waited_worth_logging, Output, PendingOutput};
use crate::config::log;
use crate::player::{Loudness, Repeat};

use super::{Engine, End};

/// Имя выхода Windows по умолчанию.
#[cfg(windows)]
fn default_output_name() -> Option<String> {
    use rodio::cpal::traits::HostTrait;
    use rodio::DeviceTrait;
    rodio::cpal::default_host().default_output_device()?.name().ok()
}

/// Многоканальные выходы Windows (виртуальные 7.1 у гарнитур) искажают f32, а i32 играют чисто: cpal#892.
#[cfg(windows)]
fn open_surround() -> Option<Output> {
    use rodio::cpal::traits::HostTrait;
    use rodio::cpal::SampleFormat;
    use rodio::DeviceTrait;
    let dev = rodio::cpal::default_host().default_output_device()?;
    let def = dev.default_output_config().ok()?;
    if def.channels() <= 2 || def.sample_format() == SampleFormat::I32 {
        return None;
    }
    let rate = def.sample_rate();
    let cfg = dev
        .supported_output_configs()
        .ok()?
        .find(|c| {
            c.sample_format() == SampleFormat::I32
                && c.channels() == def.channels()
                && c.min_sample_rate() <= rate
                && rate <= c.max_sample_rate()
        })?
        .with_sample_rate(rate);
    let out = Output::open_with(&dev, cfg).ok()?;
    log(format!("аудиовыход: {} каналов, i32", def.channels()));
    Some(out)
}

/// Только выход по умолчанию: `try_default` при неудаче молча берёт любое другое устройство (#53).
pub(super) fn open_output() -> Result<Output, rodio::StreamError> {
    use rodio::cpal::traits::HostTrait;
    #[cfg(windows)]
    if let Some(out) = open_surround() {
        return Ok(out);
    }
    #[cfg(target_os = "macos")]
    match Output::open_hal() {
        Ok(out) => return Ok(out),
        Err(e) => log(format!("аудиовыход: напрямую не открылся: {e}")),
    }
    let dev = rodio::cpal::default_host().default_output_device().ok_or(rodio::StreamError::NoDevice)?;
    Output::open(&dev)
}

/// Открыть выход и дождаться: во вспомогательном потоке (там и остаётся `cpal::Stream`).
#[cfg(not(target_os = "android"))]
fn open_blocking() -> Result<(crate::audio::output::OutputHandle, Duration), String> {
    PendingOutput::start(open_output).wait()
}

/// На Android выход остаётся на потоке движка, как и было.
#[cfg(target_os = "android")]
fn open_blocking() -> Result<(crate::audio::output::OutputHandle, Duration), String> {
    let at = Instant::now();
    open_output().map(|out| (out.into_handle(), at.elapsed())).map_err(|e| e.to_string())
}

#[cfg(windows)]
pub(super) const NO_OUTPUT: &str = "Не найдено аудиоустройство";
#[cfg(not(windows))]
pub(super) const NO_OUTPUT: &str = "Не открылся звуковой выход по умолчанию. Для PipeWire нужен pipewire-alsa";

/// Сколько позиция может стоять на месте у играющего скачанного трека.
const STALL_LIMIT: Duration = Duration::from_secs(3);

/// Если выход снова сломался быстрее этого, не переоткрываем его, а ставим паузу до Play.
const BROKEN_AGAIN: Duration = Duration::from_secs(30);

/// Отпускать звуковую карту, пока ничего не играет. На чистом ALSA она занята монопольно, в PipeWire граф
/// остаётся на частоте этого выхода; на macOS и Windows этого нет.
pub(super) const RELEASE_IDLE: bool = cfg!(any(target_os = "android", target_os = "linux"));

/// Не открывать выход до Play. На macOS запущенный выход, даже с тишиной, перетягивает на компьютер AirPods,
/// которые играют с телефона или планшета. На Windows его открываем заранее: это может занять секунды.
pub(super) const OPEN_ON_PLAY: bool = RELEASE_IDLE || cfg!(target_os = "macos");

/// На macOS открытое устройство и без музыки тратит процессор и не даёт компьютеру заснуть. После такой паузы поток
/// останавливается, а устройство остаётся открытым: Play запускает его без долгого открытия.
const PARK_AFTER: Option<Duration> = if cfg!(target_os = "macos") { Some(Duration::from_secs(30)) } else { None };

/// После естественного конца `clear()` оставляет в rodio позицию прошлого трека до первого чтения нового
/// источника. У нового `Sink` на том же выходе счётчик свой.
pub(super) fn prepare_sink(sink: &mut Sink, create: impl FnOnce() -> Sink) {
    sink.clear();
    if !sink.get_pos().is_zero() {
        *sink = create();
        sink.pause();
    }
}

impl Engine {
    pub(super) fn sink(&self) -> Option<&Sink> {
        self.audio.as_ref().map(|(_, s)| s)
    }

    /// Пустой `Sink` под следующий трек, на паузе и с текущей громкостью.
    pub(super) fn track_sink(&mut self) -> Option<&Sink> {
        let gain = self.gain();
        let (out, sink) = self.audio.as_mut()?;
        prepare_sink(sink, || out.sink());
        sink.set_volume(gain);
        Some(sink)
    }

    /// Этап запуска в лог (до первого звука): так видно, на чём ждёт первый Play.
    pub(super) fn startup(&mut self, what: &str) {
        if let Some(born) = self.born {
            log(format!("запуск: {what} через {} мс", born.elapsed().as_millis()));
        }
    }

    pub(super) fn ensure_audio(&mut self) -> bool {
        if self.audio.is_none() {
            let started = Instant::now();
            if let Some(out) = self.parked.take().filter(|out| out.play()) {
                log(format!("звук: устройство запущено за {} мс", started.elapsed().as_millis()));
                let sink = out.sink();
                self.audio = Some((out, sink));
                return true;
            }
            // Заранее начатое открытие не повторяем: ждём его. Не вышло или не начиналось — открываем как раньше.
            let mut res = self.prewarm.take().map(PendingOutput::wait);
            let prewarmed = res.is_some();
            if let Some(Err(e)) = &res {
                log(format!("audio device: {e}"));
                res = None;
            }
            let res = res.unwrap_or_else(open_blocking);
            match res {
                Ok((out, took)) => {
                    log(format!("звук: устройство открыто за {} мс", took.as_millis()));
                    if prewarmed && waited_worth_logging(started.elapsed()) {
                        log(format!("звук: ждали устройство {} мс", started.elapsed().as_millis()));
                    }
                    let sink = out.sink();
                    self.audio = Some((out, sink));
                    #[cfg(windows)]
                    {
                        self.out_name = default_output_name();
                    }
                }
                Err(e) => log(format!("audio device: {e}")),
            }
        }
        self.audio.is_some()
    }

    pub(super) fn gain(&self) -> f32 {
        if self.system_volume.is_some() {
            // Громкость одна, системная: вторая внутри плеера только занижала бы её.
            return 1.0;
        }
        let v = self.volume;
        match self.loudness {
            Loudness::Square => v * v,
            Loudness::Decibels if v <= 0.0 => 0.0,
            Loudness::Decibels => 10f32.powf((v - 1.0) * 50.0 / 20.0),
        }
    }

    pub(super) fn apply_volume(&self) {
        let gain = self.gain();
        for s in self.sink().into_iter().chain(&self.fading) {
            s.set_volume(gain);
        }
    }

    /// Источник для звука: эквалайзер, декодирование наперёд и затухание для кроссфейда.
    pub(super) fn source(&mut self, src: Decoded, fade_in: Duration) -> impl rodio::Source<Item = f32> + Send + 'static {
        self.fade_out = Arc::default();
        self.feed = Arc::default();
        let rate = self.audio.as_ref().map_or_else(|| src.sample_rate(), |(out, _)| out.sample_rate());
        let eq = Eq::new(src, self.eq.clone());
        Fade::new(Ahead::new(eq, rate).fed_by(self.feed.clone()), fade_in, self.fade_out.clone())
    }

    pub(super) fn crossfade_due(&self) -> bool {
        if self.crossfade.is_zero() || !self.loaded || self.paused || self.fading.is_some() || self.q.repeat == Repeat::One {
            return false;
        }
        if self.current_buf.as_ref().is_some_and(|buf| !buf.done() || buf.error().is_some()) {
            return false;
        }
        let next_ready = match (self.q.queue.front(), &self.prefetch) {
            (Some(next), Some((key, _))) => key.matches(&next.id),
            _ => false,
        };
        let fade = self.crossfade.as_secs_f32();
        let duration = self.sh().duration;
        next_ready && duration > 3.0 * fade && duration - self.pos() <= fade
    }

    pub(super) fn start_crossfade(&mut self) {
        let Some((out, sink)) = &mut self.audio else { return };
        let old = std::mem::replace(sink, out.sink());
        self.fade_out.start(self.crossfade);
        self.fade_in = self.crossfade;
        // advance() глушит затухающий поток через stop_audio(), поэтому он отдаётся после.
        self.advance(End::Finished);
        self.fading = Some(old);
    }

    /// Закрывает выход, запомнив позицию: `resume` откроет его снова через `restore_at`.
    pub(super) fn release_output(&mut self) {
        if self.loaded && self.audio.is_some() {
            self.held_pos = Some(self.pos());
        }
        // Закрытие выхода дожидается колбэка, а тот может стоять на недокачанном.
        self.feed.cut.store(true, Ordering::SeqCst);
        self.audio = None;
        self.fading = None;
    }

    /// Долгая пауза: остановить поток, не закрывая устройство. Дальше всё как у отпущенного выхода (`release_output`):
    /// `Sink` нет, место в `held_pos`, Play откроет источник заново.
    pub(super) fn park_idle(&mut self) {
        let Some(after) = PARK_AFTER else { return };
        if !self.standing() || self.audio.is_none() {
            self.idle_since = None;
            return;
        }
        if self.idle_since.get_or_insert_with(Instant::now).elapsed() < after {
            return;
        }
        self.idle_since = None;
        if self.loaded {
            self.held_pos = Some(self.pos());
        }
        self.feed.cut.store(true, Ordering::SeqCst);
        self.fading = None;
        if let Some((out, sink)) = self.audio.take() {
            drop(sink);
            out.pause();
            self.parked = Some(out);
        }
    }

    /// Играть больше нечего: отпустить карту там, где она иначе остаётся занятой.
    pub(super) fn release_idle(&mut self) {
        if RELEASE_IDLE {
            self.release_output();
        }
    }

    pub(super) fn pos(&self) -> f32 {
        // Перемотка ждёт докачки: звук стоит, а место уже новое.
        if let Some(sec) = self.seek_wait {
            return sec.max(0.0);
        }
        match self.sink() {
            Some(s) => s.get_pos().as_secs_f32(),
            None => self.held_pos.unwrap_or(0.0),
        }
    }

    #[cfg(windows)]
    pub(super) fn check_output(&mut self) {
        if self.audio.is_none() || self.out_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.out_checked = Instant::now();
        let now = default_output_name();
        if now == self.out_name {
            return;
        }
        log(format!("аудиовыход: {} → {}", self.out_name.as_deref().unwrap_or("нет"), now.as_deref().unwrap_or("нет")));
        let pos = self.pos();
        self.reopen_output(pos, now.is_some());
    }

    pub(super) fn check_stall(&mut self) {
        let pos = self.pos();
        let playing = self.loaded
            && !self.paused
            && self.current_buf.as_ref().is_some_and(|b| b.done())
            && self.sink().is_some_and(|s| !s.empty());
        if !playing || pos != self.stall.0 {
            self.stall = (pos, Instant::now());
            return;
        }
        if self.stall.1.elapsed() < STALL_LIMIT {
            return;
        }
        log(format!("звук встал на {pos:.1} с, выход переоткрывается"));
        self.stall = (pos, Instant::now());
        self.reopen_output(pos, true);
    }

    pub(super) fn check_broken(&mut self) {
        if self.audio.as_ref().is_some_and(|(out, _)| out.moved()) {
            // На паузе новый выход не занимаем: откроет Play.
            if self.standing() {
                self.release_output();
                return;
            }
            log("выход сменился, переоткрывается");
            self.reopen_output(self.pos(), true);
            return;
        }
        if !self.audio.as_ref().is_some_and(|(out, _)| out.broken()) {
            return;
        }
        let again = self.broke_at.is_some_and(|at| at.elapsed() < BROKEN_AGAIN);
        self.broke_at = Some(Instant::now());
        let pos = self.pos();
        log(if again { "выход сломался снова, пауза до Play" } else { "выход сломался, переоткрывается" });
        self.reopen_output(pos, !again);
    }

    fn reopen_output(&mut self, pos: f32, available: bool) {
        self.feed.cut.store(true, Ordering::SeqCst);
        self.audio = None;
        self.fading = None;
        #[cfg(windows)]
        {
            self.out_name = None;
        }
        if !self.loaded {
            return;
        }
        if !available || !self.restore_at(self.restore_from(pos)) {
            self.held_pos = Some(pos);
            if !self.paused {
                self.paused = true;
                if let Some(l) = &mut self.wave.listen {
                    l.stop();
                    l.pause = true;
                }
            }
            (self.notify)();
        }
    }

    /// С какого места открыть источник заново. Место перемотки ещё не докачано: открываем с начала
    /// (`restore_at` при этом молчит), на место поставит сама перемотка.
    pub(super) fn restore_from(&self, pos: f32) -> f32 {
        if self.seek_wait.is_some() { 0.0 } else { pos }
    }

    pub(super) fn restore_at(&mut self, pos: f32) -> bool {
        let Some(buf) = self.current_buf.clone() else { return false };
        if !self.ensure_audio() {
            return false;
        }
        let Ok(src) = Decoded::open_buf(buf.reader(), false) else { return false };
        let src = self.source(src, Duration::ZERO);
        let (vol, paused) = (self.gain(), self.paused);
        let Some(sink) = self.sink() else { return false };
        sink.pause();
        sink.set_volume(vol);
        sink.append(src);
        if let Err(e) = sink.try_seek(Duration::from_secs_f32(pos)) {
            log(format!("seek: {e:?}"));
        }
        if !paused && self.seek_wait.is_none() {
            sink.play();
        }
        self.held_pos = None;
        // Открытие могло занять время: не принять его за зависание вывода.
        self.stall = (pos, Instant::now());
        true
    }

    pub(super) fn stop_audio(&mut self) {
        if let Some(s) = self.sink() {
            // Пустой `Sink` — сразу после кроссфейда: флаг оборвал бы затухающий трек.
            if !s.empty() {
                self.feed.cut.store(true, Ordering::SeqCst);
            }
            s.clear();
        }
        self.fading = None;
        self.loaded = false;
        self.held_pos = None;
        self.seek_wait = None;
    }

    /// Можно ли перематывать на `sec`, не дожидаясь загрузки.
    pub(super) fn seek_ready(&self, sec: f32) -> bool {
        let Some(buf) = &self.current_buf else { return true };
        let duration = self.sh().duration;
        buf.covers(if duration > 0.0 { f64::from(sec / duration) } else { 0.0 })
    }

    pub(super) fn do_seek(&mut self, sec: f32) {
        // Звук у края докачанного: колбэк ждёт байтов, и `try_seek` ждал бы их вместе с ним.
        // Источник открываем заново, это место уже скачано. Близость края прикидываем заранее: ожидание
        // могло вот-вот начаться, а при переменном битрейте прикидка ошибается, и важен сам флаг.
        let starving = self.feed.starving.load(Ordering::SeqCst) || !self.seek_ready(self.pos() + 1.0);
        if let Some(s) = self.sink().filter(|_| starving) {
            self.feed.cut.store(true, Ordering::SeqCst);
            s.clear();
            // Второй clear — обнулить счётчик очистки в rodio: иначе он съел бы новый источник.
            self.track_sink();
            if !self.restore_at(sec.max(0.0)) {
                log("seek: источник не открылся");
            }
            return;
        }
        if let Some(s) = self.sink() {
            if let Err(e) = s.try_seek(Duration::from_secs_f32(sec.max(0.0))) {
                log(format!("seek: {e:?}"));
            }
            // Пока перемотка ждала докачки, звук стоял.
            if !self.paused {
                s.play();
            }
        } else if self.held_pos.is_some() {
            self.held_pos = Some(sec.max(0.0));
        }
    }
}
