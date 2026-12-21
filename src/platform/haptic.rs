//! Тактильный отклик трекпада (Force Touch / Taptic Engine) на macOS. Трекпад отзывается,
//! только пока на нём лежат пальцы — как раз при свайпе и прокрутке громкости. На других ОС — пусто.

/// Вид щелчка.
#[derive(Clone, Copy)]
pub enum Haptic {
    /// Шаг: переключение трека, очередные 10% громкости.
    Step,
    /// Упор: громкость дошла до 0 или 100%.
    Edge,
}

/// Щёлкнуть трекпадом. Звать из главного потока (колбэки Slint оттуда и приходят).
#[cfg(target_os = "macos")]
pub fn tap(kind: Haptic) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime, NSHapticFeedbackPerformer};
    if MainThreadMarker::new().is_none() {
        return;
    }
    let pattern = match kind {
        Haptic::Step => NSHapticFeedbackPattern::Alignment,
        Haptic::Edge => NSHapticFeedbackPattern::LevelChange,
    };
    NSHapticFeedbackManager::defaultPerformer().performFeedbackPattern_performanceTime(pattern, NSHapticFeedbackPerformanceTime::Now);
}

#[cfg(not(target_os = "macos"))]
pub fn tap(_kind: Haptic) {}
