// Мини-плеер на KDE Wayland. Протокол Wayland не даёт приложению ни поставить окно поверх
// остальных, ни выбрать его место, поэтому это делает KWin по просьбе приложения
// (src/platform/kwin.rs подставляет значения вместо __ИМЁН__ и грузит скрипт через D-Bus).
//
// mini   — поверх всех окон и в угол рабочей области (или туда, куда плашку перетащили
//          в прошлый раз); куда её перетащат теперь, сообщить приложению.
// normal — снять «поверх всех» и поставить окно по центру монитора, где была плашка.
//          Развёрнутое окно KWin запоминает «до разворота» по плашке в углу, и кнопка
//          «восстановить» увела бы его за край: подменяем это место на центр с RESTORE.
//
// Размер окно меняет само и чуть позже (ответ на configure), поэтому место пересчитывается
// при каждой смене размера в первые SETTLE мс. Пока окно тянут мышью, его не трогаем.
(function () {
    const PID = __PID__;
    const MODE = "__MODE__";
    const SAVED = __SAVED__;
    const RESTORE = __RESTORE__;
    const BUS = "__BUS__";
    const GAP = 16;
    const SETTLE = 1500;

    let w = null;
    for (const c of workspace.windowList()) {
        if (c.pid === PID && c.normalWindow) {
            w = c;
            break;
        }
    }
    if (!w) {
        return;
    }

    function outputAt(x, y) {
        for (const o of workspace.screens) {
            const g = o.geometry;
            if (x >= g.x && x < g.x + g.width && y >= g.y && y < g.y + g.height) {
                return o;
            }
        }
        return null;
    }

    function moveTo(out, x, y) {
        const a = workspace.clientArea(KWin.MaximizeArea, out, workspace.currentDesktop);
        const g = w.frameGeometry;
        x = Math.round(Math.max(a.x, Math.min(x, a.x + a.width - g.width)));
        y = Math.round(Math.max(a.y, Math.min(y, a.y + a.height - g.height)));
        if (Math.round(g.x) !== x || Math.round(g.y) !== y) {
            w.frameGeometry = { x: x, y: y, width: g.width, height: g.height };
        }
    }

    let settling = true;
    const timer = new QTimer();
    timer.singleShot = true;
    timer.interval = SETTLE;
    timer.timeout.connect(function () {
        settling = false;
    });

    function follow(place) {
        place();
        w.frameGeometryChanged.connect(function () {
            if (settling && !w.move && !w.resize) {
                place();
            }
        });
        timer.start();
    }

    if (MODE === "mini") {
        w.keepAbove = true;
        workspace.activeWindow = w;
        const out = (SAVED && outputAt(SAVED.x + 1, SAVED.y + 1)) || w.output;
        follow(function () {
            if (SAVED) {
                moveTo(out, SAVED.x, SAVED.y);
                return;
            }
            const a = workspace.clientArea(KWin.MaximizeArea, out, workspace.currentDesktop);
            const g = w.frameGeometry;
            moveTo(out, a.x + a.width - g.width - GAP, a.y + a.height - g.height - GAP);
        });
        w.interactiveMoveResizeFinished.connect(function () {
            settling = false;
            if (BUS) {
                const g = w.frameGeometry;
                callDBus(BUS, "/io/github/yamusic_rs/KWin", "io.github.yamusic_rs.KWin", "MiniMoved", g.x + "," + g.y);
            }
        });
    } else {
        w.keepAbove = false;
        const out = w.output;
        if (!RESTORE) {
            follow(function () {
                const a = workspace.clientArea(KWin.MaximizeArea, out, workspace.currentDesktop);
                const g = w.frameGeometry;
                moveTo(out, a.x + (a.width - g.width) / 2, a.y + (a.height - g.height) / 2);
            });
        } else {
            let done = false;
            const restore = function () {
                if (done || !settling || w.maximizeMode !== 3) {
                    return;
                }
                done = true;
                const a = workspace.clientArea(KWin.MaximizeArea, out, workspace.currentDesktop);
                // RESTORE — размер содержимого, а frameGeometry — вместе с рамкой KWin (системная
                // рамка): прибавляем её, снятую с развёрнутого окна. Боковые рамки развёрнутому
                // окну Breeze не рисует, поэтому тема с ними потеряет несколько пикселей ширины.
                const fg = w.frameGeometry, cg = w.clientGeometry;
                const width = Math.min(RESTORE.width + (fg.width - cg.width), a.width);
                const height = Math.min(RESTORE.height + (fg.height - cg.height), a.height);
                w.setMaximize(false, false);
                w.frameGeometry = {
                    x: Math.round(a.x + (a.width - width) / 2),
                    y: Math.round(a.y + (a.height - height) / 2),
                    width: width,
                    height: height,
                };
                w.setMaximize(true, true);
            };
            w.maximizedChanged.connect(restore);
            timer.start();
            restore();
        }
    }
})();
