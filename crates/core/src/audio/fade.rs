//! Громкость трека плавно нарастает в начале и плавно уходит по команде: так треки
//! перетекают друг в друга при кроссфейде.

use rodio::source::SeekError;
use rodio::Source;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Как часто источник проверяет, не пора ли затухать.
const CHECK_EVERY: u32 = 512;

/// Пульт затухания: живёт у плеера, пока сам трек играет в звуковом потоке.
#[derive(Default)]
pub struct FadeOut {
    ms: AtomicU32,
}

impl FadeOut {
    /// Начать затухание: за `over` трек сойдёт на нет и закончится.
    pub fn start(&self, over: Duration) {
        self.ms.store(over.as_millis().clamp(1, u32::MAX as u128) as u32, Ordering::Relaxed);
    }
}

/// Источник, громкость которого нарастает в начале и уходит по команде [`FadeOut`].
pub struct Fade<S> {
    inner: S,
    out: Arc<FadeOut>,
    gain: f32,
    step: f32,
    fading_out: bool,
    count: u32,
}

impl<S: Source<Item = f32>> Fade<S> {
    /// `fade_in` — за сколько громкость дойдёт до полной; ноль — сразу полная.
    pub fn new(inner: S, fade_in: Duration, out: Arc<FadeOut>) -> Self {
        let step = step_for(&inner, fade_in);
        let gain = if step > 0.0 { 0.0 } else { 1.0 };
        Fade { inner, out, gain, step, fading_out: false, count: 0 }
    }
}

/// Шаг громкости на сэмпл, чтобы пройти от 0 до 1 за `over`.
fn step_for<S: Source<Item = f32>>(s: &S, over: Duration) -> f32 {
    let samples = over.as_secs_f32() * s.sample_rate() as f32 * s.channels().max(1) as f32;
    if samples >= 1.0 { 1.0 / samples } else { 0.0 }
}

impl<S: Source<Item = f32>> Iterator for Fade<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if !self.fading_out {
            self.count += 1;
            if self.count >= CHECK_EVERY {
                self.count = 0;
                let ms = self.out.ms.load(Ordering::Relaxed);
                if ms > 0 {
                    self.fading_out = true;
                    self.step = -step_for(&self.inner, Duration::from_millis(ms as u64));
                }
            }
        }
        if self.step != 0.0 {
            self.gain = (self.gain + self.step).clamp(0.0, 1.0);
            if self.fading_out && self.gain <= 0.0 {
                return None;
            }
            if !self.fading_out && self.gain >= 1.0 {
                self.step = 0.0;
            }
        }
        Some(self.inner.next()? * self.gain)
    }
}

impl<S: Source<Item = f32>> Source for Fade<S> {
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Частота тестов: маленькая, чтобы нарастание и затухание считались в десятках сэмплов.
    const RATE: u32 = 1000;

    /// Синтетический источник из постоянных единиц: выход `Fade` при нём равен громкости.
    fn ones(channels: u16, items: usize) -> rodio::buffer::SamplesBuffer<f32> {
        rodio::buffer::SamplesBuffer::new(channels, RATE, vec![1.0f32; items])
    }

    #[test]
    fn fade_in_zero_passes_source_through() {
        // Ноль нарастания: громкость сразу полная, выход совпадает со входом.
        let fade = Fade::new(ones(1, 300), Duration::ZERO, Arc::new(FadeOut::default()));
        let items: Vec<f32> = fade.collect();
        assert_eq!(items.len(), 300);
        assert!(items.iter().all(|&v| v == 1.0));
    }

    #[test]
    fn fade_in_ramps_up_and_holds_one() {
        // 16 мс при 1000 Гц: моно — 16 сэмплов нарастания, стерео — 32 (каналы входят в шаг).
        for (channels, ramp) in [(1, 16usize), (2, 32)] {
            let fade =
                Fade::new(ones(channels, 400), Duration::from_millis(16), Arc::new(FadeOut::default()));
            let items: Vec<f32> = fade.collect();
            assert_eq!(items.len(), 400);
            assert!(items.iter().all(|&v| (0.0..=1.0).contains(&v)), "громкость вне [0, 1]");
            for w in items[..ramp].windows(2) {
                assert!(w[1] >= w[0], "нарастание не монотонно: {w:?}");
            }
            // До полной громкости доходит через ramp сэмплов, допуск — пара сэмплов.
            let full = items.iter().position(|&v| v >= 1.0 - 1e-4).expect("громкость не дошла до 1");
            assert!((full as isize - ramp as isize).abs() <= 2, "{channels} кан.: {full} != {ramp}");
            // Дальше держится на единице.
            assert!(items[ramp + 2..].iter().all(|&v| v == 1.0));
        }
    }

    #[test]
    fn fade_out_before_reading_shortens_stream() {
        // Команда дана до чтения: падение начинается не позже CHECK_EVERY сэмплов,
        // монотонно, и поток кончается раньше входа.
        // Моно: за 10 мс при 1000 Гц нужно 10 шагов, стерео — 20 (каналы входят в шаг).
        for channels in [1u16, 2] {
            let fade_n = (0.010f32 * RATE as f32 * channels as f32) as usize;
            let out = Arc::new(FadeOut::default());
            let fade = Fade::new(ones(channels, 2000), Duration::ZERO, out.clone());
            out.start(Duration::from_millis(10));
            let items: Vec<f32> = fade.collect();
            let drop = items.iter().position(|&v| v < 1.0 - 1e-6).expect("затухание не началось");
            assert!(drop <= CHECK_EVERY as usize, "падение позже CHECK_EVERY: {drop}");
            assert!(items[..drop].iter().all(|&v| v == 1.0));
            for w in items[drop..].windows(2) {
                assert!(w[1] < w[0], "громкость падает не монотонно: {w:?}");
            }
            assert!(items.len() < 2000, "поток не кончился раньше входа");
            // Точная длина: команда замечается на CHECK_EVERY-м вызове next(), и на этом же
            // вызове громкость уже уменьшается на шаг. Дальше нужно ещё fade_n − 1 уменьшений,
            // и вызов, на котором gain <= 0, возвращает None и сэмпла не даёт.
            // Выходит CHECK_EVERY − 1 + fade_n − 1 = CHECK_EVERY + fade_n − 2 элементов.
            let expect = CHECK_EVERY as usize + fade_n - 2;
            assert!(
                items.len() + 1 >= expect && items.len() <= expect + 1,
                "длина {}: жду {expect}±1",
                items.len()
            );
        }
    }

    #[test]
    fn fade_out_mid_ramp_goes_down_from_current_level() {
        // Команда посреди нарастания: громкость продолжает нарастать до следующей проверки
        // CHECK_EVERY, а затем уходит вниз от набранного уровня, не прыгая вверх.
        let out = Arc::new(FadeOut::default());
        let mut fade = Fade::new(ones(1, 2000), Duration::from_millis(512), out.clone());
        let mut items: Vec<f32> = (&mut fade).take(256).collect();
        out.start(Duration::from_millis(128));
        items.extend(fade);
        assert!(items.iter().all(|&v| (0.0..=1.0).contains(&v)), "громкость вне [0, 1]");
        for w in items[..256].windows(2) {
            assert!(w[1] >= w[0], "нарастание до команды не монотонно: {w:?}");
        }
        // Падение начинается только на проверке CHECK_EVERY и ниже уровня, дошедшего до неё.
        let fall = items.windows(2).position(|w| w[1] < w[0]).expect("затухание не началось");
        assert_eq!(fall, CHECK_EVERY as usize - 2, "падение не на проверке: {}", fall);
        assert!(items[fall + 1] <= items[fall], "громкость прыгнула вверх");
        for w in items[fall + 1..].windows(2) {
            assert!(w[1] < w[0], "после начала падения громкость растёт: {w:?}");
        }
        // items[510] — последний сэмпл нарастания: шаг 1/512, после 511 increments gain = 511/512.
        // items[511] — первый сэмпл падения: на вызове 512 (count дошёл до CHECK_EVERY)
        // команда замечена, шаг стал −1/128 (затухание за 128 мс), и gain уменьшился до 511/512 − 1/128 = 507/512.
        assert!((items[fall] - 511.0 / 512.0).abs() < 1e-6, "уровень падения {}", items[fall]);
        assert!(items.len() < 2000, "поток не кончился раньше входа");
    }

    #[test]
    fn without_fade_out_stream_ends_with_input() {
        // Команды затухания нет: выход такой же длины, как вход, и держит единицу после нарастания.
        let fade = Fade::new(ones(1, 1000), Duration::from_millis(16), Arc::new(FadeOut::default()));
        let items: Vec<f32> = fade.collect();
        assert_eq!(items.len(), 1000);
        assert!(items[100..].iter().all(|&v| v == 1.0));
    }

    #[test]
    fn source_props_pass_through() {
        // channels, sample_rate и total_duration передаются от внутреннего источника.
        let inner = ones(2, 100);
        let fade = Fade::new(inner.clone(), Duration::ZERO, Arc::new(FadeOut::default()));
        assert_eq!(fade.channels(), inner.channels());
        assert_eq!(fade.sample_rate(), inner.sample_rate());
        assert_eq!(fade.total_duration(), inner.total_duration());
        assert_eq!(fade.current_frame_len(), inner.current_frame_len());
    }
}
