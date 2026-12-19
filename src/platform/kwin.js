// Мини-плеер на KDE Wayland. Протокол Wayland не даёт приложению ни поставить окно поверх
// остальных, ни выбрать его место, поэтому это делает KWin по просьбе приложения
// (src/platform/kwin.rs подставляет значения вместо __ИМЁН__ и грузит скрипт через D-Bus).
//
// mini   — поверх всех окон, на прежнее место плашки (SAVED) или в угол рабочей области;
//          куда плашку перетащат теперь, сообщить приложению (оно хранит место в настройках).
// normal — снять «поверх всех» и поставить окно по центру монитора, где была плашка.
//          Развёрнутое окно KWin запоминает «до разворота» по плашке в углу, и кнопка
//          «восстановить» увела бы его за край: подменяем это место на центр.
//
// Размер окно меняет само и позже (ответ на configure), поэтому место подстраивается при
// каждой смене размера, пока содержимое не станет SIZE (логические пиксели) — или пока не
// выйдет DEADLINE, если KWin размер не дал. Пока окно тянут мышью, его не трогаем.
(function () {
    const PID = __PID__;
    const MODE = "__MODE__";
    const SAVED = __SAVED__;
    const SIZE = __SIZE__;
    const MAXIMIZED = __MAXIMIZED__;
    const BUS = "__BUS__";
    const GAP = 16;
    const DEADLINE = 3000;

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

    function area(out) {
        return workspace.clientArea(KWin.MaximizeArea, out, workspace.currentDesktop);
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
        const a = area(out);
        const g = w.frameGeometry;
        x = Math.round(Math.max(a.x, Math.min(x, a.x + a.width - g.width)));
        y = Math.round(Math.max(a.y, Math.min(y, a.y + a.height - g.height)));
        if (Math.round(g.x) !== x || Math.round(g.y) !== y) {
            w.frameGeometry = { x: x, y: y, width: g.width, height: g.height };
        }
    }

    function sized() {
        const c = w.clientGeometry;
        return Math.abs(c.width - SIZE.width) <= 1 && Math.abs(c.height - SIZE.height) <= 1;
    }

    let following = true;
    const deadline = new QTimer();
    deadline.singleShot = true;
    deadline.interval = DEADLINE;
    deadline.timeout.connect(function () {
        following = false;
    });

    // `step` зовётся сразу и при каждой смене геометрии, пока не вернёт true.
    function follow(step) {
        const tick = function () {
            if (following && !w.move && !w.resize && step()) {
                following = false;
            }
        };
        w.frameGeometryChanged.connect(tick);
        w.maximizedChanged.connect(tick);
        deadline.start();
        tick();
    }

    if (MODE === "mini") {
        w.keepAbove = true;
        workspace.activeWindow = w;
        const out = (SAVED && outputAt(SAVED.x + 1, SAVED.y + 1)) || w.output;
        follow(function () {
            if (SAVED) {
                moveTo(out, SAVED.x, SAVED.y);
            } else {
                const a = area(out);
                const g = w.frameGeometry;
                moveTo(out, a.x + a.width - g.width - GAP, a.y + a.height - g.height - GAP);
            }
            return sized();
        });
        w.interactiveMoveResizeFinished.connect(function () {
            following = false;
            if (BUS) {
                const g = w.frameGeometry;
                callDBus(BUS, "/io/github/yamusic_rs/KWin", "io.github.yamusic_rs.KWin", "MiniMoved", g.x + "," + g.y);
            }
        });
    } else if (!MAXIMIZED) {
        w.keepAbove = false;
        const out = w.output;
        follow(function () {
            const a = area(out);
            const g = w.frameGeometry;
            moveTo(out, a.x + (a.width - g.width) / 2, a.y + (a.height - g.height) / 2);
            return sized();
        });
    } else {
        w.keepAbove = false;
        const out = w.output;
        follow(function () {
            if (w.maximizeMode !== 3) {
                return false;
            }
            // SIZE — содержимое, а frameGeometry — вместе с рамкой KWin (системная рамка):
            // прибавляем её, снятую с развёрнутого окна. Боковые рамки развёрнутому окну
            // Breeze не рисует, поэтому тема с ними потеряет несколько пикселей ширины.
            const a = area(out);
            const fg = w.frameGeometry, cg = w.clientGeometry;
            const width = Math.min(SIZE.width + (fg.width - cg.width), a.width);
            const height = Math.min(SIZE.height + (fg.height - cg.height), a.height);
            following = false;
            w.setMaximize(false, false);
            w.frameGeometry = {
                x: Math.round(a.x + (a.width - width) / 2),
                y: Math.round(a.y + (a.height - height) / 2),
                width: width,
                height: height,
            };
            w.setMaximize(true, true);
            return true;
        });
    }
})();
