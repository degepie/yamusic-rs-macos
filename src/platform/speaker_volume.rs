//! Громкость компьютера и колонки как одна, пока управляем колонкой (macOS): клавиши громкости меняют
//! колонку, ползунок системы показывает её уровень. Вернули музыку сюда — громкость прежняя.
//! Пока музыка играет здесь, плеер и телефон показывают и меняют ту же громкость системы.
//! Систему слушаем через CoreAudio: разрешений это не требует, перехватывать клавиши не нужно.

/// Меньше этого уровни считаем одинаковыми.
const SAME: f32 = 0.005;
/// Колонка округляет громкость по-своему: такую разницу обратно в систему не пишем, иначе
/// следующее нажатие клавиши возвращало бы её на прежнее место.
const ROUNDING: f32 = 0.06;

/// Уровень остался прежним.
fn same(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() < SAME,
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Какой уровень кому передать. Без вызовов системы: их делает `imp`.
#[derive(Clone, Copy, Debug)]
struct Follow {
    /// Последний известный уровень компьютера.
    here: f32,
    /// Последний уровень, который показала колонка.
    there: f32,
}

impl Follow {
    /// Система сообщила об уровне: что послать колонке. Свои же изменения не возвращаем.
    fn heard_here(&mut self, level: f32) -> Option<f32> {
        if (level - self.here).abs() < SAME {
            return None;
        }
        self.here = level;
        Some(level)
    }

    /// Колонка показала уровень: что поставить в системе.
    fn heard_there(&mut self, level: f32) -> Option<f32> {
        if (level - self.there).abs() < SAME {
            return None;
        }
        self.there = level;
        ((level - self.here).abs() > ROUNDING).then_some(level)
    }
}

#[cfg(target_os = "macos")]
pub use imp::{follow, scale_here, set, set_here, watch};

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use super::Follow;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    type Listener = extern "C" fn(u32, u32, *const Address, *mut c_void) -> i32;

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
        fn AudioObjectSetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: u32, data: *const c_void) -> i32;
        fn AudioObjectAddPropertyListener(object: u32, address: *const Address, listener: Listener, data: *mut c_void) -> i32;
        fn AudioObjectRemovePropertyListener(object: u32, address: *const Address, listener: Listener, data: *mut c_void) -> i32;
    }

    const fn code(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    const SYSTEM: u32 = 1;
    const DEFAULT_OUTPUT: Address = Address { selector: code(b"dOut"), scope: code(b"glob"), element: 0 };
    /// Общая громкость устройства: та же, что у клавиш и ползунка системы.
    const VOLUME: Address = Address { selector: code(b"vmvc"), scope: code(b"outp"), element: 0 };
    const MUTE: Address = Address { selector: code(b"mute"), scope: code(b"outp"), element: 0 };

    /// `T` — ровно тот тип, что у свойства: f32 у громкости, u32 у остальных.
    fn get<T: Default>(object: u32, address: &Address) -> Option<T> {
        let mut value = T::default();
        let mut size = size_of::<T>() as u32;
        // SAFETY: буфер — живая переменная указанного размера, CoreAudio пишет не больше `size`.
        let status = unsafe { AudioObjectGetPropertyData(object, address, 0, std::ptr::null(), &mut size, (&raw mut value).cast()) };
        (status == 0 && size == size_of::<T>() as u32).then_some(value)
    }

    fn put<T>(object: u32, address: &Address, value: T) {
        // SAFETY: значение живёт до конца вызова, размер — его собственный.
        unsafe { AudioObjectSetPropertyData(object, address, 0, std::ptr::null(), size_of::<T>() as u32, (&raw const value).cast()) };
    }

    /// Зовётся из потока CoreAudio: здесь только передаём событие главному потоку.
    extern "C" fn changed(_object: u32, _count: u32, _addresses: *const Address, _data: *mut c_void) -> i32 {
        let _ = slint::invoke_from_event_loop(on_change);
        0
    }

    struct Active {
        /// `None` — у выхода нет громкости (монитор по HDMI): ждём, пока выберут другой.
        output: Option<Output>,
        follow: Follow,
        /// Отдать громкость колонке.
        send: fn(f32),
    }

    /// Метки слушателей: колонка и постоянный присмотр снимаются отдельно, хотя функция у них одна.
    const STATION: usize = 1;
    const HERE: usize = 2;

    /// Слушать смену выхода по умолчанию.
    fn listen_output(tag: usize) {
        // SAFETY: слушатель — статическая функция, метка — только число.
        unsafe { AudioObjectAddPropertyListener(SYSTEM, &DEFAULT_OUTPUT, changed, tag as *mut c_void) };
    }

    fn default_output() -> Option<u32> {
        get::<u32>(SYSTEM, &DEFAULT_OUTPUT).filter(|d| *d != 0)
    }

    /// Выход компьютера и его громкость до колонки.
    struct Output {
        tag: usize,
        device: u32,
        volume: f32,
        muted: bool,
    }

    impl Output {
        fn open(tag: usize) -> Option<Self> {
            let device = default_output()?;
            let volume = get::<f32>(device, &VOLUME)?;
            let muted = get::<u32>(device, &MUTE).is_some_and(|m| m != 0);
            for address in [&VOLUME, &MUTE] {
                // SAFETY: слушатель — статическая функция, метка — только число; снимается в `stop`.
                unsafe { AudioObjectAddPropertyListener(device, address, changed, tag as *mut c_void) };
            }
            Some(Self { tag, device, volume, muted })
        }

        fn level(&self) -> Option<f32> {
            let muted = get::<u32>(self.device, &MUTE).is_some_and(|m| m != 0);
            if muted { Some(0.0) } else { get::<f32>(self.device, &VOLUME) }
        }

        /// Поставить уровень; в ответе — каким его сделала система.
        fn set(&self, level: f32) -> f32 {
            if level > 0.0 && get::<u32>(self.device, &MUTE).is_some_and(|m| m != 0) {
                put(self.device, &MUTE, 0u32);
            }
            put(self.device, &VOLUME, level.clamp(0.0, 1.0));
            self.level().unwrap_or(level)
        }

        fn stop(&self) {
            for address in [&VOLUME, &MUTE] {
                // SAFETY: та же пара «функция, метка», что в `open`.
                unsafe { AudioObjectRemovePropertyListener(self.device, address, changed, self.tag as *mut c_void) };
            }
        }

        /// Вернуть всё как было до колонки.
        fn close(self) {
            self.stop();
            put(self.device, &VOLUME, self.volume);
            put(self.device, &MUTE, u32::from(self.muted));
        }
    }

    thread_local! {
        static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
        static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
    }

    /// Громкость системы, которую видит телефон, пока музыка играет здесь.
    struct Watch {
        /// `None` — у выхода нет громкости: телефон меняет громкость плеера.
        output: Option<Output>,
        level: Option<f32>,
        /// Сообщить плееру громкость системы.
        send: fn(Option<f32>),
    }

    /// Следить за громкостью системы до конца работы приложения.
    pub fn watch(send: fn(Option<f32>)) {
        listen_output(HERE);
        let output = Output::open(HERE);
        let level = output.as_ref().and_then(Output::level);
        WATCH.set(Some(Watch { output, level, send }));
        send(level);
    }

    /// Умножить громкость системы и сообщить плееру; `false` — у выхода её нет.
    pub fn scale_here(factor: f32) -> bool {
        let out = WATCH.with_borrow_mut(|w| {
            let w = w.as_mut()?;
            let o = w.output.as_ref()?;
            // Не `level()` и не `set()`: при выключенном звуке это 0, и прежний уровень пропал бы.
            let volume = get::<f32>(o.device, &VOLUME)?;
            put(o.device, &VOLUME, (volume * factor).clamp(0.0, 1.0));
            w.level = o.level();
            Some((w.send, w.level))
        });
        if let Some((send, level)) = out {
            send(level);
        }
        out.is_some()
    }

    /// Громкость сменили в плеере или с телефона. Пока играет колонка, ползунок системы показывает её: тогда не трогаем.
    pub fn set_here(level: f32) {
        let station = ACTIVE.with_borrow(Option::is_some);
        let back = WATCH.with_borrow_mut(|w| {
            let w = w.as_mut()?;
            if station {
                return Some((w.send, w.level));
            }
            w.level = w.output.as_ref().map(|o| o.set(level));
            None
        });
        if let Some((send, level)) = back {
            send(level);
        }
    }

    /// Сменились выход или громкость системы: сообщить плееру. Свои же изменения не возвращаем.
    fn check_here() {
        if ACTIVE.with_borrow(Option::is_some) {
            return;
        }
        let out = WATCH.with_borrow_mut(|w| {
            let w = w.as_mut()?;
            if default_output() != w.output.as_ref().map(|o| o.device) {
                if let Some(old) = w.output.take() {
                    old.stop();
                }
                w.output = Output::open(HERE);
            }
            let level = w.output.as_ref().and_then(Output::level);
            if super::same(level, w.level) {
                return None;
            }
            w.level = level;
            Some((w.send, level))
        });
        if let Some((send, level)) = out {
            send(level);
        }
    }

    /// Сверка: `Some` — управляем колонкой с такой громкостью, `None` — музыка здесь или мы выходим.
    pub fn follow(station: Option<f32>, send: fn(f32)) {
        let returned = station.is_none() && ACTIVE.with_borrow(Option::is_some);
        ACTIVE.with_borrow_mut(|active| match (station, active.as_mut()) {
            (None, None) => {}
            (None, Some(_)) => {
                if let Some(a) = active.take() {
                    // SAFETY: снимаем то, что поставили при начале.
                    unsafe { AudioObjectRemovePropertyListener(SYSTEM, &DEFAULT_OUTPUT, changed, STATION as *mut c_void) };
                    if let Some(output) = a.output {
                        output.close();
                    }
                }
            }
            (Some(level), None) => {
                listen_output(STATION);
                let output = Output::open(STATION);
                let here = output.as_ref().map_or(level, |o| o.set(level));
                *active = Some(Active { output, follow: Follow { here, there: level }, send });
            }
            (Some(level), Some(a)) => {
                if let Some(level) = a.follow.heard_there(level) {
                    a.set(level);
                }
            }
        });
        if returned {
            check_here();
        }
    }

    /// Громкость колонки сменили в самом плеере: система показывает её сразу.
    pub fn set(level: f32) {
        ACTIVE.with_borrow_mut(|active| {
            if let Some(a) = active.as_mut() {
                a.set(level);
            }
        });
    }

    impl Active {
        fn set(&mut self, level: f32) {
            self.follow.here = self.output.as_ref().map_or(level, |o| o.set(level));
        }
    }

    /// Система сообщила о перемене: другой выход или другая громкость.
    fn on_change() {
        let out = ACTIVE.with_borrow_mut(|active| {
            let a = active.as_mut()?;
            if default_output() != a.output.as_ref().map(|o| o.device) {
                if let Some(old) = a.output.take() {
                    old.close();
                }
                a.output = Output::open(STATION);
                let there = a.follow.there;
                a.set(there);
                return None;
            }
            let level = a.output.as_ref()?.level()?;
            a.follow.heard_here(level).map(|level| (a.send, level))
        });
        if let Some((send, level)) = out {
            send(level);
        }
        check_here();
    }
}

#[cfg(test)]
mod tests {
    use super::{same, Follow};

    #[test]
    fn output_without_volume_differs_from_any_level() {
        assert!(same(Some(0.25), Some(0.252)) && same(None, None));
        assert!(!same(Some(0.25), Some(0.3)) && !same(None, Some(0.0)));
    }

    #[test]
    fn keys_change_the_station_and_our_own_changes_do_not_come_back() {
        let mut f = Follow { here: 0.4, there: 0.4 };
        assert_eq!(f.heard_here(0.4), None, "эхо своей установки");
        assert_eq!(f.heard_here(0.4375), Some(0.4375));
        // Плеер ещё показывает прежнюю громкость колонки: назад её не ставим.
        assert_eq!(f.heard_there(0.4), None);
        assert_eq!(f.heard_there(0.4375), None);
    }

    #[test]
    fn rounding_by_the_station_does_not_hold_the_keys_back() {
        let mut f = Follow { here: 0.4, there: 0.4 };
        let mut level = 0.4;
        for _ in 0..4 {
            level += 0.0625;
            assert_eq!(f.heard_here(level), Some(level));
            // Колонка округлила до десятых.
            assert_eq!(f.heard_there((level * 10.0).round() / 10.0), None);
        }
    }

    #[test]
    fn volume_changed_on_the_station_itself_is_shown_here() {
        let mut f = Follow { here: 0.4, there: 0.4 };
        assert_eq!(f.heard_there(0.7), Some(0.7));
        assert_eq!(f.heard_there(0.7), None);
    }
}
