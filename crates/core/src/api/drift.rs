//! Отладочный отчёт о неизвестных полях в ответах API.
//!
//! Парсеры разбирают `serde_json::Value` вручную, поэтому новое или переименованное поле Яндекс
//! остаётся незамеченным. Этот модуль сравнивает ключи объекта со списком известных и пишет в лог
//! только те, которых нет. В обычной работе отчёт выключен: включается переменной окружения
//! `YAMUSIC_API_DRIFT` (любая непустая, кроме "0"); каждый ключ сообщается один раз за запуск.

use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Ключи верхнего уровня объекта `v`, которых нет в `known`, отсортированные.
pub fn unknown_keys(v: &Value, known: &[&str]) -> Vec<String> {
    let Some(obj) = v.as_object() else { return Vec::new() };
    let mut keys: Vec<String> =
        obj.keys().filter(|k| !known.contains(&k.as_str())).cloned().collect();
    keys.sort();
    keys
}

/// Отчёт включён: `YAMUSIC_API_DRIFT` задана, не пуста и не "0". Значение читается один раз.
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("YAMUSIC_API_DRIFT")
            .ok()
            .filter(|v| !v.is_empty() && v != "0")
            .is_some()
    })
}

/// true только при первом вызове для пары (kind, key) за время работы процесса.
fn first_time(kind: &str, key: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    seen.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{kind}:{key}"))
}

/// Для каждого неизвестного ключа объекта `v`, которого ещё не сообщали, пишет строку в лог.
pub fn report(kind: &str, v: &Value, known: &[&str]) {
    if !enabled() {
        return;
    }
    for key in unknown_keys(v, known) {
        if first_time(kind, &key) {
            crate::config::log(format!("API: у «{kind}» новое поле «{key}»"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_keys_finds_new() {
        let v = json!({"id": 1, "title": "A", "newField": true});
        assert_eq!(unknown_keys(&v, &["id", "title"]), vec!["newField"]);
    }

    #[test]
    fn unknown_keys_all_known_is_empty() {
        let v = json!({"id": 1, "title": "A"});
        assert!(unknown_keys(&v, &["id", "title"]).is_empty());
    }

    #[test]
    fn unknown_keys_not_object_is_empty() {
        assert!(unknown_keys(&json!([1, 2]), &["id"]).is_empty());
        assert!(unknown_keys(&json!("текст"), &["id"]).is_empty());
    }

    #[test]
    fn first_time_reports_once_per_pair() {
        let kind = "тест_первый_раз";
        assert!(first_time(kind, "ключА"));
        assert!(!first_time(kind, "ключА"));
        assert!(first_time("тест_первый_раз", "ключБ"));
        assert!(first_time("тест_другой_вид", "ключА"));
    }
}
