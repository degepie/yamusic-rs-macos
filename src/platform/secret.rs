//! Где хранить токен. Windows: шифрование DPAPI, расшифровать может только та же учётная
//! запись на том же компьютере, в config.json лежит base64 шифротекста. Linux: связка ключей
//! пользователя через Secret Service, в config.json только имя записи.

#[cfg(windows)]
use base64::Engine as _;

/// Дополнительная «соль» DPAPI: другие программы того же пользователя без неё не расшифруют.
/// Старое имя оставлено намеренно: с другой солью сохранённые токены перестанут читаться.
#[cfg(windows)]
const ENTROPY: &[u8] = b"yamusic-lite token v1";

#[cfg(windows)]
mod dpapi {
    use super::ENTROPY;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData as _) };
        v
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = unsafe {
            CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take(out))
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = unsafe {
            CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take(out))
    }
}

/// Связка ключей Linux через Secret Service (GNOME Keyring, KWallet, KeePassXC). Секрет лежит
/// там, в config.json остаётся только имя записи. Сессия шифрованная (Диффи — Хеллман и AES),
/// так что по шине D-Bus секрет открытым не идёт.
#[cfg(target_os = "linux")]
mod keyring {
    use yamusic_core::config::log;
    use secret_service::blocking::SecretService;
    use secret_service::EncryptionType;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    /// Что уже лежит в связке: те же значения повторно не пишем. Конфиг сохраняется на каждое
    /// изменение настроек, а запись в связку — это запрос по D-Bus.
    static STORED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    /// Службы нет (нет шины или демона): до конца работы больше не пытаемся.
    static MISSING: AtomicBool = AtomicBool::new(false);

    fn attributes(name: &str) -> HashMap<&str, &str> {
        HashMap::from([("application", "yamusic-rs"), ("secret", name)])
    }

    fn label(name: &str) -> String {
        let what = match name {
            "refresh" => "токен обновления",
            "musixmatch" => "токен Musixmatch",
            _ => "токен входа",
        };
        format!("{}: {what}", env!("APP_NAME"))
    }

    fn with<R>(f: impl FnOnce(&SecretService) -> Result<R, secret_service::Error>) -> Option<R> {
        if MISSING.load(Ordering::Relaxed) {
            return None;
        }
        let ss = match SecretService::connect(EncryptionType::Dh) {
            Ok(ss) => ss,
            Err(e) => {
                MISSING.store(true, Ordering::Relaxed);
                log(format!("связка ключей недоступна, токен останется в config.json: {e}"));
                return None;
            }
        };
        f(&ss).map_err(|e| log(format!("связка ключей: {e}"))).ok()
    }

    fn cached(f: impl FnOnce(&mut HashMap<String, String>)) {
        f(STORED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new));
    }

    pub fn store(name: &str, secret: &str) -> bool {
        let mut same = false;
        cached(|m| same = m.get(name).is_some_and(|v| v == secret));
        if same {
            return true;
        }
        let saved = with(|ss| {
            let c = ss.get_default_collection().or_else(|_| ss.get_any_collection())?;
            c.unlock()?;
            c.create_item(&label(name), attributes(name), secret.as_bytes(), true, "text/plain")?;
            Ok(())
        });
        if saved.is_some() {
            cached(|m| {
                m.insert(name.into(), secret.into());
            });
        }
        saved.is_some()
    }

    pub fn load(name: &str) -> Option<String> {
        let secret = with(|ss| {
            let found = ss.search_items(attributes(name))?;
            let Some(item) = found.unlocked.first().or(found.locked.first()) else { return Ok(None) };
            // ensure_unlocked только проверяет. KeePassXC отдаёт записи запертыми до Unlock (#81).
            item.unlock()?;
            Ok(String::from_utf8(item.get_secret()?).ok())
        })??;
        cached(|m| {
            m.insert(name.into(), secret.clone());
        });
        Some(secret)
    }

    pub fn remove(name: &str) {
        let mut known = false;
        cached(|m| known = m.remove(name).is_some());
        if known {
            with(|ss| {
                let found = ss.search_items(attributes(name))?;
                found.unlocked.iter().chain(&found.locked).try_for_each(|i| {
                    i.unlock()?;
                    i.delete()
                })
            });
        }
    }
}

/// Keychain macOS: оба токена одной записью (generic password, служба — bundle id
/// `io.github.yamusic-rs`, учётная запись `tokens`, значение — JSON `{имя: секрет}`).
///
/// Как советует Apple (TN3137), сначала data protection keychain: доступ к нему по группе
/// из entitlements подписи, без запросов пароля. Но entitlement `application-identifier`
/// требует provisioning profile, а у бесплатной команды он живёт 7 дней, после чего macOS
/// не запускает приложение. Поэтому без entitlement — связка «вход». Запись там создаёт само приложение, и доступ к ней привязан к его подписи:
/// с сертификатом разработчика — к сертификату и команде, так что пересборки пароль не
/// спрашивают. С ad-hoc-подписью — к хешу бинарника, и каждая сборка спросит заново.
#[cfg(target_os = "macos")]
mod keychain {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::{CFString, CFStringRef};
    use security_framework_sys::access_control::kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly;
    use security_framework_sys::base::{errSecItemNotFound, errSecSuccess};
    use security_framework_sys::item::{
        kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecReturnData,
        kSecUseDataProtectionKeychain, kSecValueData,
    };
    use security_framework_sys::keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate};
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};
    use yamusic_core::config::log;

    type SecTaskRef = *const std::ffi::c_void;
    extern "C" {
        static kSecAttrAccessible: CFStringRef;
        fn SecTaskCreateFromSelf(allocator: *const std::ffi::c_void) -> SecTaskRef;
        fn SecTaskCopyValueForEntitlement(task: SecTaskRef, entitlement: CFStringRef, error: *mut *const std::ffi::c_void) -> CFTypeRef;
    }

    const SERVICE: &str = "io.github.yamusic-rs";
    const ACCOUNT: &str = "tokens";

    /// Содержимое записи; None — ещё не читали.
    static CACHE: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);
    /// true — data protection keychain, false — связка «вход». Выясняется один раз.
    static PROTECTED: OnceLock<bool> = OnceLock::new();

    fn key(k: CFStringRef) -> CFString {
        unsafe { CFString::wrap_under_get_rule(k) }
    }

    fn query(protected: bool) -> Vec<(CFString, CFType)> {
        let mut q = vec![
            (key(unsafe { kSecClass }), key(unsafe { kSecClassGenericPassword }).as_CFType()),
            (key(unsafe { kSecAttrService }), CFString::new(SERVICE).as_CFType()),
            (key(unsafe { kSecAttrAccount }), CFString::new(ACCOUNT).as_CFType()),
        ];
        if protected {
            q.push((key(unsafe { kSecUseDataProtectionKeychain }), CFBoolean::true_value().as_CFType()));
        }
        q
    }

    /// Прочитать запись: Ok(None) — записи нет, Err — ошибка Keychain.
    fn copy(protected: bool) -> Result<Option<Vec<u8>>, i32> {
        let mut q = query(protected);
        q.push((key(unsafe { kSecReturnData }), CFBoolean::true_value().as_CFType()));
        let dict = CFDictionary::from_CFType_pairs(&q);
        let mut ret: CFTypeRef = std::ptr::null();
        match unsafe { SecItemCopyMatching(dict.as_concrete_TypeRef(), &mut ret) } {
            s if s == errSecSuccess && !ret.is_null() => {
                let data = unsafe { CFType::wrap_under_create_rule(ret) };
                Ok(data.downcast::<CFData>().map(|d| d.bytes().to_vec()))
            }
            s if s == errSecItemNotFound => Ok(None),
            s => Err(s),
        }
    }

    /// Есть ли у процесса entitlement с идентификатором приложения: без него data protection
    /// keychain отвечает на запись `errSecMissingEntitlement`, а на чтение — «записи нет».
    fn has_app_identifier() -> bool {
        unsafe {
            let task = SecTaskCreateFromSelf(std::ptr::null());
            if task.is_null() {
                return false;
            }
            let _task = CFType::wrap_under_create_rule(task as CFTypeRef);
            let name = CFString::new("com.apple.application-identifier");
            let value = SecTaskCopyValueForEntitlement(task, name.as_concrete_TypeRef(), std::ptr::null_mut());
            if value.is_null() {
                return false;
            }
            drop(CFType::wrap_under_create_rule(value));
            true
        }
    }

    fn protected() -> bool {
        *PROTECTED.get_or_init(|| {
            let on = has_app_identifier();
            log(if on { "токены: Keychain (data protection)" } else { "токены: Keychain (связка «вход»)" });
            on
        })
    }

    /// `Err` — Keychain не ответил (заперт, отказ пользователя): это не «записи нет».
    fn read() -> Result<BTreeMap<String, String>, ()> {
        match copy(protected()) {
            Ok(Some(raw)) => Ok(serde_json::from_slice(&raw).unwrap_or_default()),
            Ok(None) => Ok(BTreeMap::new()),
            Err(s) => {
                log(format!("Keychain: не прочитать токены (OSStatus {s})"));
                Err(())
            }
        }
    }

    /// Обновить запись, а если её нет — создать. Пустая карта — удалить запись.
    fn write(map: &BTreeMap<String, String>) -> bool {
        let protected = protected();
        let q = CFDictionary::from_CFType_pairs(&query(protected));
        if map.is_empty() {
            let s = unsafe { SecItemDelete(q.as_concrete_TypeRef()) };
            return s == errSecSuccess || s == errSecItemNotFound;
        }
        let Ok(raw) = serde_json::to_vec(map) else { return false };
        let value = (key(unsafe { kSecValueData }), CFData::from_buffer(&raw).as_CFType());
        let update = CFDictionary::from_CFType_pairs(std::slice::from_ref(&value));
        let mut s = unsafe { SecItemUpdate(q.as_concrete_TypeRef(), update.as_concrete_TypeRef()) };
        if s == errSecItemNotFound {
            let mut add = query(protected);
            add.push(value);
            add.push((key(unsafe { kSecAttrLabel }), CFString::new(env!("APP_NAME")).as_CFType()));
            if protected {
                // Токен нужен и при заблокированном экране (музыка играет, токен обновляется),
                // и не должен переезжать на другой Mac из резервной копии.
                add.push((
                    key(unsafe { kSecAttrAccessible }),
                    key(unsafe { kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly }).as_CFType(),
                ));
            }
            let add = CFDictionary::from_CFType_pairs(&add);
            s = unsafe { SecItemAdd(add.as_concrete_TypeRef(), std::ptr::null_mut()) };
        }
        if s != errSecSuccess {
            log(format!("Keychain: не сохранить токены (OSStatus {s})"));
        }
        s == errSecSuccess
    }

    /// Содержимое записи из кэша; пустой кэш заполняется чтением. Чтение не вышло — кэш остаётся
    /// пустым и `None`: писать поверх нельзя, это затёрло бы остальные токены, а следующее
    /// обращение прочитает запись заново.
    fn filled(
        cache: &mut Option<BTreeMap<String, String>>,
        read: impl FnOnce() -> Result<BTreeMap<String, String>, ()>,
    ) -> Option<&mut BTreeMap<String, String>> {
        if cache.is_none() {
            *cache = Some(read().ok()?);
        }
        cache.as_mut()
    }

    fn with<R>(f: impl FnOnce(&mut BTreeMap<String, String>) -> R) -> Option<R> {
        let mut cache = CACHE.lock().unwrap();
        filled(&mut cache, read).map(f)
    }

    pub fn store(name: &str, plain: &str) -> bool {
        with(|map| {
            if map.get(name).is_some_and(|v| v == plain) {
                return true;
            }
            let old = map.insert(name.to_string(), plain.to_string());
            let ok = write(map);
            if !ok {
                match old {
                    Some(v) => map.insert(name.to_string(), v),
                    None => map.remove(name),
                };
            }
            ok
        })
        .unwrap_or(false)
    }

    pub fn load(name: &str) -> Option<String> {
        with(|map| map.get(name).cloned()).flatten()
    }

    pub fn remove(name: &str) {
        with(|map| {
            if map.remove(name).is_some() {
                write(map);
            }
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        }

        #[test]
        fn failed_read_is_not_cached_and_retried_next_time() {
            let mut cache = None;
            assert!(filled(&mut cache, || Err(())).is_none(), "после ошибки писать нельзя");
            assert!(cache.is_none(), "пустая карта не запоминается, иначе запись затёрла бы остальные токены");
            let got = filled(&mut cache, || Ok(map(&[("token", "a"), ("refresh", "b")]))).unwrap();
            assert_eq!(got.len(), 2, "следующее обращение прочитало запись заново");
        }

        #[test]
        fn missing_record_is_an_empty_map_not_an_error() {
            let mut cache = None;
            let got = filled(&mut cache, || Ok(BTreeMap::new())).unwrap();
            assert!(got.is_empty());
            assert!(cache.is_some());
        }

        #[test]
        fn cached_record_is_not_read_again() {
            let mut cache = Some(map(&[("token", "a")]));
            let got = filled(&mut cache, || panic!("читать второй раз не нужно")).unwrap();
            assert_eq!(got.get("token").map(String::as_str), Some("a"));
        }
    }
}

/// Префикс в config.json: секрет лежит в связке ключей, а не рядом.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const IN_KEYRING: &str = "keyring:";

/// Спрятать секрет для хранения в конфиге. `name` различает секреты в связке ключей Linux,
/// DPAPI на Windows он не нужен. None — спрятать негде.
pub fn seal(name: &str, plain: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let _ = name;
        dpapi::protect(plain.as_bytes()).map(|b| base64::engine::general_purpose::STANDARD.encode(b))
    }
    #[cfg(target_os = "linux")]
    {
        keyring::store(name, plain).then(|| format!("{IN_KEYRING}{name}"))
    }
    #[cfg(target_os = "macos")]
    {
        keychain::store(name, plain).then(|| format!("{IN_KEYRING}{name}"))
    }
    // Android: config.json и так лежит в личной папке приложения, другим приложениям её не прочесть.
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (name, plain);
        None
    }
}

/// Достать секрет из конфига; None — чужая учётная запись, нет записи или испорченные данные.
pub fn open(sealed: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let raw = base64::engine::general_purpose::STANDARD.decode(sealed.trim()).ok()?;
        String::from_utf8(dpapi::unprotect(&raw)?).ok()
    }
    #[cfg(target_os = "linux")]
    {
        keyring::load(sealed.trim().strip_prefix(IN_KEYRING)?)
    }
    #[cfg(target_os = "macos")]
    {
        keychain::load(sealed.trim().strip_prefix(IN_KEYRING)?)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = sealed;
        None
    }
}

/// Секрет больше не нужен (вышли из аккаунта). DPAPI ничего не хранит, связку ключей чистим.
pub fn forget(name: &str) {
    #[cfg(target_os = "linux")]
    keyring::remove(name);
    #[cfg(target_os = "macos")]
    keychain::remove(name);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = name;
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn roundtrip() {
        let s = super::seal("token", "y0_secret").unwrap();
        assert!(!s.contains("y0_secret"));
        assert_eq!(super::open(&s).as_deref(), Some("y0_secret"));
        assert_eq!(super::open("AAAA"), None);
    }
}
