//! Пульт в интерфейсе: список устройств в меню, подпись режима, громкость устройства и ошибки.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Instant;

use slint::{ComponentHandle, Image};
use yamusic_core::player::{Cmd, DeviceKind, ListKind, RemoteLink, Shared, Source, PHONE_MUSIC, STATION_PREFIX};

use super::{with_ctx, App, Ctx, MenuEntry};

const HERE: &str = "dev-here";
const WAIT: &str = "dev-wait";
const READY: &str = "dev:";
const OFFLINE: &str = "dev-off:";
const PHONE: &str = "dev-phone:";
const SPEAKERS: &str = "dev-speakers";
const NONE: &str = "Устройств нет. Откройте Яндекс Музыку на телефоне или колонке";

/// Строка списка устройств.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub id: String,
    pub text: String,
    pub kind: Option<DeviceKind>,
    pub checked: bool,
}

impl Row {
    fn new(id: impl Into<String>, text: String, kind: Option<DeviceKind>, checked: bool) -> Self {
        Self { id: id.into(), text, kind, checked }
    }
}

/// Строки списка: «Этот компьютер», подходящие устройства, недоступные в конце. Колонка, пока музыка
/// здесь управляет телефон, неактивна с подписью «музыка с телефона»: проверка в движке главная, это подсказка. Пока токена колонок
/// Яндекса нет (`speakers` — он есть), внизу пункт, который его подключает.
pub(super) fn device_rows(s: &Shared, speakers: bool, tr: &dyn Fn(&str) -> String) -> Vec<Row> {
    let active = s.remote.as_ref().map(|r| r.id.as_str());
    let mut rows = vec![Row::new(HERE, tr("Этот компьютер"), Some(DeviceKind::Computer), active.is_none())];
    let (online, offline): (Vec<_>, Vec<_>) = s.devices.iter().filter(|d| d.can_play).partition(|d| !d.offline);
    if online.is_empty() && offline.is_empty() {
        // Пока соединение не поднялось, пустой список ещё ничего не значит.
        rows.push(Row::new(WAIT, tr(if s.remote_link == RemoteLink::Online { NONE } else { "Ищем устройства…" }), None, false));
    }
    let title = |t: &str| if t.is_empty() { tr("Устройство") } else { t.to_owned() };
    for d in online {
        if s.phone_music && d.id.starts_with(STATION_PREFIX) {
            rows.push(Row::new(format!("{PHONE}{}", d.id), format!("{} · {}", title(&d.title), tr("музыка с телефона")), Some(d.kind), false));
        } else {
            rows.push(Row::new(format!("{READY}{}", d.id), title(&d.title), Some(d.kind), active == Some(d.id.as_str())));
        }
    }
    for d in offline {
        rows.push(Row::new(format!("{OFFLINE}{}", d.id), format!("{} · {}", title(&d.title), tr("не в сети")), Some(d.kind), false));
    }
    if !speakers {
        rows.push(Row::new(SPEAKERS, tr("Подключить колонки Яндекса…"), Some(DeviceKind::Speaker), false));
    }
    rows
}

/// Подпись режима пульта; пусто, пока музыка играет здесь.
pub(super) fn label(s: &Shared, tr: &dyn Fn(&str) -> String) -> String {
    match (&s.remote, s.remote_link) {
        (None, _) => String::new(),
        (Some(r), _) if s.remote_retrying() => format!("{} {}…", tr("Связь с"), r.title),
        (Some(r), _) => format!("{} {}", tr("Играет на"), r.title),
    }
}

/// Подпись, пока музыка играет здесь.
fn here_label(s: &Shared, tr: &dyn Fn(&str) -> String) -> String {
    let here = tr("Играет здесь");
    if s.phone_music { format!("{here} · {}", tr("музыка с телефона")) } else { here }
}

/// Ширина списка устройств: длинные имена и пояснения не должны обрываться.
fn menu_width(rows: &[Row]) -> f32 {
    let longest = rows.iter().map(|r| r.text.chars().count()).max().unwrap_or(0);
    (80.0 + 8.0 * longest as f32).clamp(275.0, 480.0)
}

/// Устройство, которым управляем, не принимает громкость (так отвечает iPhone).
pub(super) fn volume_locked(s: &Shared) -> bool {
    let Some(r) = &s.remote else { return false };
    s.devices.iter().find(|d| d.id == r.id).is_some_and(|d| !d.can_set_volume())
}

/// Источник для интерфейса: в режиме пульта локальная волна или список не показываются,
/// а вместо них подпись устройства (как у списка, который не волна).
pub(super) fn shown_source<'a>(s: &'a Shared, label: &str) -> Cow<'a, Source> {
    if s.remote.is_none() {
        return Cow::Borrowed(&s.source);
    }
    Cow::Owned(Source::List { kind: ListKind::Tracks, id: String::new(), title: label.to_owned() })
}

fn kind_icon(kind: DeviceKind) -> Image {
    let svg: &[u8] = match kind {
        DeviceKind::Computer => include_bytes!("../../icons/devices/computer.svg"),
        DeviceKind::Phone => include_bytes!("../../icons/devices/phone.svg"),
        DeviceKind::Speaker => include_bytes!("../../icons/devices/speaker.svg"),
        DeviceKind::Tv => include_bytes!("../../icons/devices/tv.svg"),
        DeviceKind::Watch => include_bytes!("../../icons/devices/watch.svg"),
        DeviceKind::Other => include_bytes!("../../icons/devices/other.svg"),
    };
    Image::load_from_svg_data(svg).unwrap_or_default()
}

/// Что интерфейс помнит о пульте.
#[derive(Default)]
pub(super) struct RemoteUi {
    /// Строки открытого списка устройств; `None` — он не показан.
    shown: Option<Vec<Row>>,
    /// Где открыто последнее меню: пункт «Играть на устройстве» открывает список на его месте.
    at: (f32, f32, bool),
    /// Соединению сообщено, что список открыт.
    link_open: bool,
    /// Номер последней исполненной просьбы телефона о громкости.
    #[cfg(target_os = "macos")]
    phone_volume: u64,
    /// Устройство при прошлой сверке.
    id: Option<String>,
    /// Пульт или связь были при прошлой сверке: ошибка вслед за их концом тоже показывается.
    active: bool,
    /// Какую ошибку плеера уже разобрали.
    error: Option<Instant>,
}

impl RemoteUi {
    /// Открыто какое-то меню: списка устройств больше нет, если это не он сам.
    pub(super) fn menu_shown(&mut self, at: (f32, f32, bool)) {
        self.shown = None;
        self.at = at;
    }
}

/// Громкость, выбранная клавишами компьютера, пока управляем колонкой.
#[cfg(target_os = "macos")]
fn send_volume(level: f32) {
    with_ctx(|c| {
        c.player.send(Cmd::Volume(level));
        c.ui().global::<App>().set_volume(level);
    });
}

/// Громкость у плеера, клавиш и телефона одна — системная. Звать до входа: её же называет приёмник.
/// При первом запуске системную убавляем на громкость плеера: он теперь играет в полную, и звук стал бы громче.
#[cfg(target_os = "macos")]
pub(super) fn watch_volume(player: &yamusic_core::player::Player, cfg: &mut yamusic_core::config::Config) {
    thread_local! { static PLAYER: std::cell::OnceCell<yamusic_core::player::Player> = const { std::cell::OnceCell::new() }; }
    let _ = PLAYER.with(|p| p.set(player.clone()));
    crate::platform::speaker_volume::watch(|level| {
        PLAYER.with(|p| {
            if let Some(p) = p.get() {
                p.send(Cmd::SystemVolume(level));
            }
        });
    });
    if !cfg.system_volume {
        // Без входа приложение ещё не играло: убавлять нечего.
        if cfg.token.is_some() && !crate::platform::speaker_volume::scale_here(cfg.volume) {
            return;
        }
        cfg.system_volume = true;
        cfg.save();
    }
}

impl Ctx {
    /// Пульт в интерфейсе: подпись, громкость, ошибки и список устройств. Вызывается из `sync_player`.
    pub(super) fn sync_remote(self: &Rc<Self>, s: &Shared) -> String {
        let tr = |t: &str| crate::i18n::tr(t);
        let ui = self.ui();
        let app = ui.global::<App>();
        let label = label(s, &tr);
        app.set_remote_label(label.as_str().into());
        app.set_here_label(here_label(s, &tr).into());
        app.set_phone_music(s.phone_music);
        app.set_volume_locked(volume_locked(s));
        #[cfg(target_os = "macos")]
        crate::platform::speaker_volume::follow(s.remote.as_ref().filter(|r| r.is_station()).map(|_| s.volume), send_volume);
        #[cfg(target_os = "macos")]
        if let Some((level, n)) = s.phone_volume.filter(|(_, n)| self.st.borrow().remote.phone_volume != *n) {
            self.st.borrow_mut().remote.phone_volume = n;
            crate::platform::speaker_volume::set_here(level);
        }

        let (switched, error) = {
            let mut st = self.st.borrow_mut();
            let r = &mut st.remote;
            // Приёмник держит соединение всегда: занято, только когда управляем устройством или открыт список.
            let busy = s.remote.is_some() || (r.link_open && s.remote_link != RemoteLink::Off);
            let id = s.remote.as_ref().map(|d| d.id.as_str());
            let switched = r.id.as_deref() != id;
            if switched {
                r.id = id.map(str::to_owned);
            }
            let fresh = s.error.as_ref().filter(|(_, at)| r.error != Some(*at));
            // Ошибки обычной игры интерфейс не показывал и не показывает: только пульта.
            let error = fresh.filter(|_| busy || r.active || r.link_open).map(|(e, _)| e.clone());
            if let Some((_, at)) = fresh {
                r.error = Some(*at);
            }
            r.active = busy;
            (switched, error)
        };
        if switched {
            // Очередь теперь другая, а подпись над ней — про устройство: пусть соберётся заново.
            self.st.borrow_mut().playback.queue_ids = vec![String::new()];
        }
        if let Some(e) = error {
            self.toast(e);
        }
        self.sync_devices(s, &app);
        label
    }

    /// Список открыт — соединение живёт; закрыт чем угодно (выбор, клик мимо, прокрутка, Esc,
    /// другое меню, скрытое окно) — закрывается. Сверка здесь, а не в каждом месте закрытия.
    fn sync_devices(self: &Rc<Self>, s: &Shared, app: &App) {
        let mut open = self.st.borrow().remote.shown.is_some();
        if open {
            let hidden = !super::pages::wave::window_shown(self.ui().window());
            if hidden {
                app.set_menu_open(false);
            }
            if hidden || !app.get_menu_open() {
                self.st.borrow_mut().remote.shown = None;
                open = false;
            }
        }
        let was_open = std::mem::replace(&mut self.st.borrow_mut().remote.link_open, open);
        if was_open != open {
            self.player.send(Cmd::Devices(open));
        }
        if open {
            let rows = device_rows(s, self.st.borrow().cfg.speakers_token.is_some(), &|t| crate::i18n::tr(t));
            if self.st.borrow().remote.shown.as_ref() != Some(&rows) {
                let at = self.st.borrow().remote.at;
                self.render_devices(rows, at);
            }
        }
    }

    /// Показать список в меню на месте `at` (или обновить его там, где он открыт).
    fn render_devices(self: &Rc<Self>, rows: Vec<Row>, at: (f32, f32, bool)) {
        let entries = rows
            .iter()
            .map(|r| MenuEntry {
                id: r.id.as_str().into(),
                text: r.text.as_str().into(),
                icon: r.kind.map(kind_icon).unwrap_or_default(),
                own_icon: true,
                checked: r.checked,
                ..Default::default()
            })
            .collect();
        self.show_menu(entries, at.0, at.1, at.2);
        self.ui().global::<App>().set_menu_width(menu_width(&rows));
        self.st.borrow_mut().remote.shown = Some(rows);
    }

    /// Открыть список устройств у точки.
    pub(super) fn open_devices(self: &Rc<Self>, at: (f32, f32, bool)) {
        let rows = device_rows(&self.player.state(), self.st.borrow().cfg.speakers_token.is_some(), &|t| crate::i18n::tr(t));
        self.render_devices(rows, at);
        let was_open = std::mem::replace(&mut self.st.borrow_mut().remote.link_open, true);
        self.st.borrow_mut().remote.active = true;
        if !was_open {
            self.player.send(Cmd::Devices(true));
        }
    }

    /// Пункт «Играть на устройстве» в меню трека; значок свой и в классическом оформлении.
    pub(super) fn devices_entry(&self) -> MenuEntry {
        let icon = Image::load_from_svg_data(include_bytes!("../../icons/devices/cast.svg")).unwrap_or_default();
        MenuEntry { icon, own_icon: true, ..self.menu_entry("devices", "Играть на устройстве", Image::default(), false) }
    }

    /// Выбранный пункт меню «Играть на устройстве» или списка; `false` — пункт не отсюда.
    pub(super) fn device_action(self: &Rc<Self>, id: &str) -> bool {
        match id {
            "devices" => {
                let at = self.st.borrow().remote.at;
                self.open_devices(at);
            }
            HERE => self.player.send(Cmd::PlayOn(None)),
            WAIT => {}
            SPEAKERS => self.speakers_login_start(),
            _ if id.starts_with(PHONE) => self.toast(PHONE_MUSIC),
            _ if id.starts_with(&format!("{OFFLINE}{STATION_PREFIX}")) => self.toast("Колонка не отвечает в этой сети. Проверьте, что компьютер и колонка в одной сети"),
            _ => {
                if let Some(device) = id.strip_prefix(READY) {
                    self.player.send(Cmd::PlayOn(Some(device.to_owned())));
                } else if id.starts_with(OFFLINE) {
                    self.toast("Откройте Яндекс Музыку на этом устройстве");
                } else {
                    return false;
                }
            }
        }
        true
    }
}

/// Привязать колбэки пульта.
pub(super) fn bind(app: &App) {
    app.on_open_devices(|x, y, below| with_ctx(|c| c.open_devices((x, y, below))));
}

#[cfg(test)]
mod tests {
    use super::*;
    use yamusic_core::player::{Device, RemoteDevice};

    fn tr(s: &str) -> String {
        s.to_owned()
    }

    fn device(id: &str, title: &str, kind: DeviceKind, can_play: bool, offline: bool) -> Device {
        Device { id: id.into(), title: title.into(), kind, can_play, offline, volume: 0.5, volume_steps: 10 }
    }

    #[allow(clippy::field_reassign_with_default)]
    fn shared(devices: Vec<Device>, remote: Option<&str>, link: RemoteLink) -> Shared {
        let title = |id: &str| devices.iter().find(|d| d.id == id).map(|d| d.title.clone()).unwrap_or_default();
        let mut s = Shared::default();
        s.remote = remote.map(|id| RemoteDevice { id: id.into(), title: title(id) });
        s.devices = devices.into();
        s.remote_link = link;
        s
    }

    fn view(rows: &[Row]) -> Vec<(&str, bool)> {
        rows.iter().map(|r| (r.text.as_str(), r.checked)).collect()
    }

    #[test]
    fn this_computer_is_first_and_checked_until_a_device_is_picked() {
        let devices = vec![device("p", "Телефон", DeviceKind::Phone, true, false), device("s", "Колонка", DeviceKind::Speaker, true, false)];
        let rows = device_rows(&shared(devices.clone(), None, RemoteLink::Online), true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", true), ("Телефон", false), ("Колонка", false)]);
        assert_eq!(rows[1].id, "dev:p");
        assert_eq!(rows[1].kind, Some(DeviceKind::Phone));
        let rows = device_rows(&shared(devices, Some("s"), RemoteLink::Online), true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", false), ("Телефон", false), ("Колонка", true)]);
    }

    #[test]
    fn connect_item_is_last_until_speakers_token_exists() {
        let devices = vec![device("p", "Телефон", DeviceKind::Phone, true, false), device("o", "Старый", DeviceKind::Phone, true, true)];
        let without = device_rows(&shared(devices.clone(), None, RemoteLink::Online), false, &tr);
        let last = without.last().unwrap();
        assert_eq!((last.id.as_str(), last.text.as_str(), last.kind, last.checked), ("dev-speakers", "Подключить колонки Яндекса…", Some(DeviceKind::Speaker), false));
        assert_eq!(without.len(), 4, "внизу, после недоступных");
        let with = device_rows(&shared(devices, None, RemoteLink::Online), true, &tr);
        assert_eq!(with.len(), 3);
        assert!(with.iter().all(|r| r.id != "dev-speakers"));
        // Пункт есть и в пустом списке.
        let empty = device_rows(&shared(Vec::new(), None, RemoteLink::Online), false, &tr);
        assert_eq!(empty.last().unwrap().id, "dev-speakers");
    }

    #[test]
    fn devices_that_cannot_play_are_hidden_and_offline_ones_go_last() {
        let devices = vec![
            device("w", "Часы", DeviceKind::Watch, false, false),
            device("o", "Старый телефон", DeviceKind::Phone, true, true),
            device("t", "Телевизор", DeviceKind::Tv, true, false),
        ];
        let rows = device_rows(&shared(devices, None, RemoteLink::Online), true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", true), ("Телевизор", false), ("Старый телефон · не в сети", false)]);
        assert_eq!(rows[2].id, "dev-off:o", "нажатие на недоступное даёт подсказку, а не передачу");
    }

    #[test]
    fn empty_list_explains_itself_depending_on_the_link() {
        for link in [RemoteLink::Off, RemoteLink::Connecting, RemoteLink::Retrying] {
            let rows = device_rows(&shared(Vec::new(), None, link), true, &tr);
            assert_eq!(view(&rows), [("Этот компьютер", true), ("Ищем устройства…", false)], "{link:?}");
        }
        let rows = device_rows(&shared(Vec::new(), None, RemoteLink::Online), true, &tr);
        assert_eq!(view(&rows)[1].0, "Устройств нет. Откройте Яндекс Музыку на телефоне или колонке");
        // Устройства, которые не умеют играть, — всё равно что никаких.
        let rows = device_rows(&shared(vec![device("w", "Часы", DeviceKind::Watch, false, false)], None, RemoteLink::Online), true, &tr);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn unnamed_device_gets_a_placeholder_and_titles_are_translated() {
        let rows = device_rows(&shared(vec![device("x", "", DeviceKind::Other, true, true)], None, RemoteLink::Online), true, &|t| format!("<{t}>"));
        assert_eq!(rows[1].text, "<Устройство> · <не в сети>");
        assert_eq!(rows[0].text, "<Этот компьютер>");
    }

    #[test]
    fn label_follows_the_link() {
        let devices = vec![device("p", "Телефон", DeviceKind::Phone, true, false)];
        assert_eq!(label(&shared(devices.clone(), None, RemoteLink::Online), &tr), "");
        assert_eq!(label(&shared(devices.clone(), Some("p"), RemoteLink::Online), &tr), "Играет на Телефон");
        assert_eq!(label(&shared(devices, Some("p"), RemoteLink::Retrying), &tr), "Связь с Телефон…");
    }

    #[test]
    fn volume_is_locked_only_for_a_device_without_steps() {
        let mut phone = device("p", "iPhone", DeviceKind::Phone, true, false);
        assert!(!volume_locked(&shared(vec![phone.clone()], Some("p"), RemoteLink::Online)));
        phone.volume_steps = 0;
        assert!(volume_locked(&shared(vec![phone.clone()], Some("p"), RemoteLink::Online)));
        assert!(!volume_locked(&shared(vec![phone], None, RemoteLink::Online)), "здесь громкость своя");
    }

    #[test]
    fn local_source_is_hidden_while_controlling_a_device() {
        let devices = vec![device("p", "Телефон", DeviceKind::Phone, true, false)];
        let here = shared(devices.clone(), None, RemoteLink::Online);
        assert!(matches!(shown_source(&here, ""), Cow::Borrowed(Source::Wave)));
        let there = shared(devices, Some("p"), RemoteLink::Online);
        let source = shown_source(&there, "Играет на Телефон");
        assert!(source.station().is_none(), "это не волна");
        assert!(matches!(&*source, Source::List { title, .. } if title == "Играет на Телефон"));
    }

    #[test]
    fn station_is_greyed_out_while_the_music_came_from_the_phone() {
        let devices = vec![device("p", "Телефон", DeviceKind::Phone, true, false), device("station:m", "Мини", DeviceKind::Speaker, true, false)];
        let mut s = shared(devices, None, RemoteLink::Online);
        let rows = device_rows(&s, true, &tr);
        assert_eq!((rows[2].id.as_str(), rows[2].text.as_str(), rows[2].kind), ("dev:station:m", "Мини", Some(DeviceKind::Speaker)));
        s.phone_music = true;
        let rows = device_rows(&s, true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", true), ("Телефон", false), ("Мини · музыка с телефона", false)]);
        assert_eq!((rows[2].id.as_str(), rows[2].kind), ("dev-phone:station:m", Some(DeviceKind::Speaker)), "нажатие даёт подсказку, а не передачу");
        // Телефон от этого не страдает, а подпись переводится.
        let rows = device_rows(&s, true, &|t| format!("<{t}>"));
        assert_eq!(rows[2].text, "Мини · <музыка с телефона>");
        assert_eq!(rows[1].id, "dev:p");
    }

    #[test]
    fn here_label_tells_whose_music_it_is() {
        let mut s = shared(Vec::new(), None, RemoteLink::Online);
        assert_eq!(here_label(&s, &tr), "Играет здесь");
        s.phone_music = true;
        assert_eq!(here_label(&s, &tr), "Играет здесь · музыка с телефона");
    }

    #[test]
    fn menu_grows_with_the_longest_row() {
        let row = |t: &str| Row::new("x", t.to_owned(), None, false);
        assert_eq!(menu_width(&[row("Этот компьютер")]), 275.0);
        assert!(menu_width(&[row("Этот компьютер"), row("Яндекс Мини · музыка с телефона")]) > 310.0);
        assert_eq!(menu_width(&[row(NONE)]), 480.0);
    }

    #[test]
    fn station_that_does_not_answer_is_offline_and_a_chosen_one_is_checked() {
        let devices = vec![device("station:m", "Мини", DeviceKind::Speaker, true, true), device("station:l", "Лайт", DeviceKind::Speaker, true, false)];
        let rows = device_rows(&shared(devices.clone(), None, RemoteLink::Online), true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", true), ("Лайт", false), ("Мини · не в сети", false)]);
        assert_eq!(rows[2].id, "dev-off:station:m");
        let rows = device_rows(&shared(devices, Some("station:l"), RemoteLink::Off), true, &tr);
        assert_eq!(view(&rows), [("Этот компьютер", false), ("Лайт", true), ("Мини · не в сети", false)]);
    }

    #[test]
    fn station_label_follows_its_own_link_and_not_ynison() {
        let devices = vec![device("station:m", "Мини", DeviceKind::Speaker, true, false)];
        let mut s = shared(devices, Some("station:m"), RemoteLink::Retrying);
        assert_eq!(label(&s, &tr), "Играет на Мини", "обрыв Ynison колонки не касается");
        s.station_offline = true;
        assert_eq!(label(&s, &tr), "Связь с Мини…");
        s.remote_link = RemoteLink::Online;
        assert_eq!(label(&s, &tr), "Связь с Мини…");
    }
}
