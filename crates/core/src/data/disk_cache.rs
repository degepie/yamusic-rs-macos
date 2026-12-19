//! Дисковый кэш сырых байтов обложек (как пришли с сервера), ключ — url.
//! Вытеснение по mtime: попадание обновляет время файла, самые старые уходят первыми.

use crate::config::log;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

/// Потолок кэша обложек на диске.
const CAP: u64 = 96 * 1024 * 1024;
/// Вытеснение проверяется после стольких записей.
const EVICT_EVERY: usize = 64;
/// Брошенные падением временные файлы старше этого срока удаляются.
const STALE_TMP: Duration = Duration::from_secs(600);

pub struct DiskCache {
    dir: PathBuf,
    cap: u64,
    writes: AtomicUsize,
    evicting: AtomicBool,
}

static SEQ: AtomicU64 = AtomicU64::new(0);

impl DiskCache {
    /// Кэш в `dir`; `None`, если папку создать нельзя.
    pub fn new(dir: PathBuf, cap: u64) -> Option<DiskCache> {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log(format!("кэш обложек: {}: {e}", dir.display()));
            return None;
        }
        Some(DiskCache { dir, cap, writes: AtomicUsize::new(0), evicting: AtomicBool::new(false) })
    }

    /// Общий кэш процесса в `cache_dir()/covers`; при первом обращении вытеснение стартует в фоне.
    pub fn global() -> Option<&'static DiskCache> {
        static G: std::sync::OnceLock<Option<DiskCache>> = std::sync::OnceLock::new();
        G.get_or_init(|| {
            let c = DiskCache::new(crate::config::cache_dir().join("covers"), CAP)?;
            // Поток ждёт конца инициализации на `global()` и обходит папку, не задерживая первые обложки.
            let _ = std::thread::Builder::new().name("covers-evict".into()).spawn(|| {
                if let Some(c) = DiskCache::global() {
                    c.evict();
                }
            });
            Some(c)
        })
        .as_ref()
    }

    fn path(&self, url: &str) -> PathBuf {
        let h = Sha256::digest(url.as_bytes());
        let name: String = h[..16].iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(name)
    }

    /// Байты из кэша; попадание освежает mtime.
    pub fn get(&self, url: &str) -> Option<Vec<u8>> {
        let p = self.path(url);
        let bytes = std::fs::read(&p).ok()?;
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    /// Записать атомарно: временный файл рядом и `rename`.
    pub fn put(&self, url: &str, bytes: &[u8]) {
        let p = self.path(url);
        let tmp = self.dir.join(format!(
            ".{}-{:?}-{}.tmp",
            std::process::id(),
            std::thread::current().id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp_name: String = tmp.file_name().unwrap().to_string_lossy().replace(['(', ')'], "");
        let tmp = tmp.with_file_name(tmp_name);
        let res = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &p));
        if let Err(e) = res {
            log(format!("кэш обложек: запись {}: {e}", p.display()));
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        if self.writes.fetch_add(1, Ordering::Relaxed) % EVICT_EVERY == EVICT_EVERY - 1 {
            self.evict();
        }
    }

    /// Если сумма больше потолка — удалить самые старые по mtime до 80 % потолка.
    pub fn evict(&self) {
        if self.evicting.swap(true, Ordering::Acquire) {
            return;
        }
        self.evict_inner();
        self.evicting.store(false, Ordering::Release);
    }

    fn evict_inner(&self) {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(r) => r,
            Err(e) => return log(format!("кэш обложек: обход: {e}")),
        };
        let now = SystemTime::now();
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let mtime = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let path = e.path();
            if is_tmp(&path) {
                if now.duration_since(mtime).is_ok_and(|d| d > STALE_TMP) {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            files.push((mtime, m.len(), path));
        }
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= self.cap {
            return;
        }
        let goal = self.cap / 10 * 8;
        files.sort_by_key(|f| f.0);
        for (_, len, path) in files {
            if total <= goal {
                break;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => total -= len,
                Err(e) => log(format!("кэш обложек: удаление {}: {e}", path.display())),
            }
        }
    }
}

fn is_tmp(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "tmp")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yamusic-disk-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn hit_and_miss() {
        let d = tmpdir("hit");
        let c = DiskCache::new(d.clone(), 1 << 20).unwrap();
        assert!(c.get("https://a/1").is_none());
        c.put("https://a/1", b"abc");
        assert_eq!(c.get("https://a/1").as_deref(), Some(&b"abc"[..]));
        assert!(c.get("https://a/2").is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn put_leaves_no_tmp() {
        let d = tmpdir("tmp");
        let c = DiskCache::new(d.clone(), 1 << 20).unwrap();
        for i in 0..10 {
            c.put(&format!("u{i}"), &[i as u8; 100]);
        }
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(names.len(), 10);
        assert!(names.iter().all(|p| !is_tmp(p)));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn evicts_oldest_to_80_percent() {
        let d = tmpdir("evict");
        let c = DiskCache::new(d.clone(), 1000).unwrap();
        let base = SystemTime::now() - Duration::from_secs(1000);
        for i in 0..12u64 {
            c.put(&format!("u{i}"), &[0u8; 100]);
            let f = std::fs::OpenOptions::new().write(true).open(c.path(&format!("u{i}"))).unwrap();
            f.set_modified(base + Duration::from_secs(i * 10)).unwrap();
        }
        c.evict();
        // 1200 > 1000 → до ≤ 800: остаются 8 самых новых (u4..u11).
        for i in 0..4 {
            assert!(c.get(&format!("u{i}")).is_none(), "u{i} должен уйти");
        }
        for i in 4..12 {
            assert!(c.get(&format!("u{i}")).is_some(), "u{i} должен остаться");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn get_refreshes_mtime() {
        let d = tmpdir("lru");
        let c = DiskCache::new(d.clone(), 300).unwrap();
        let base = SystemTime::now() - Duration::from_secs(1000);
        for i in 0..4u64 {
            c.put(&format!("u{i}"), &[0u8; 100]);
            let f = std::fs::OpenOptions::new().write(true).open(c.path(&format!("u{i}"))).unwrap();
            f.set_modified(base + Duration::from_secs(i * 10)).unwrap();
        }
        assert!(c.get("u0").is_some()); // самый старый становится самым свежим
        c.evict(); // 400 > 300 → до ≤ 240: остаются 2
        assert!(c.get("u0").is_some());
        assert!(c.get("u3").is_some());
        assert!(c.get("u1").is_none());
        let _ = std::fs::remove_dir_all(d);
    }
}
