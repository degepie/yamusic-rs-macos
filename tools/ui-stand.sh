#!/usr/bin/env bash
# Стенд проверки интерфейса на Linux: отдельный экземпляр приложения, который не трогает
# рабочий — свои настройки и кэш, своя сессионная шина D-Bus и свой XDG_RUNTIME_DIR
# (сокет второго запуска, Wayland, Discord), без звука. Управление и снимки — через
# MCP-сервер Slint внутри приложения (tools/ui.py), экран рабочего стола не снимается.
#
#   tools/ui-stand.sh start [kwin|headless]   собрать (fast, фича ui-test) и запустить
#       kwin      — невидимый KWin (kwin_wayland --virtual), окно рисует как обычно:
#                   Skia на Vulkan, пятно «Моей волны» на видеокарте (по умолчанию)
#       headless  — совсем без экрана, программная отрисовка Slint: быстро, годится для CI
#   tools/ui-stand.sh stop | status | log
#
# Переменные: STAND_DIR (по умолчанию target/ui-stand), UI_PORT (7701), STAND_SIZE (1600x1000),
# STAND_TOKEN_FILE — файл с токеном OAuth: кладётся в config.json стенда при каждом запуске
# (приложение тут же убирает открытый токен с диска), без него стенд не вошёл в аккаунт.
# STAND_NO_BUILD=1 — не собирать, взять target/fast/yamusic-rs как есть.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
D="${STAND_DIR:-$ROOT/target/ui-stand}"
PORT="${UI_PORT:-7701}"
SIZE="${STAND_SIZE:-1600x1000}"

# Сеанс стенда (setsid): лидер — dbus-run-session с XDG_RUNTIME_DIR стенда.
ours() {
    local sid
    sid="$(cat "$D/sid" 2>/dev/null)" || return 1
    [ -r "/proc/$sid/environ" ] && tr '\0' '\n' < "/proc/$sid/environ" | grep -qx "XDG_RUNTIME_DIR=$D/run" && echo "$sid"
}

stop() {
    local sid
    if ! sid="$(ours)"; then
        echo "стенд не запущен"
        return 0
    fi
    pkill -TERM -s "$sid" || true
    for _ in $(seq 50); do
        pgrep -s "$sid" > /dev/null || break
        sleep 0.1
    done
    pkill -KILL -s "$sid" 2> /dev/null || true
    rm -f "$D/sid" "$D/run/yamusic-rs.sock"
    echo "стенд остановлен"
}

start() {
    local mode="${1:-kwin}"
    case "$mode" in kwin | headless) ;; *) echo "режим: kwin или headless" >&2; exit 2 ;; esac
    if ours > /dev/null; then
        echo "стенд уже запущен (tools/ui-stand.sh stop)" >&2
        exit 1
    fi
    if [ -z "${STAND_NO_BUILD:-}" ]; then
        cargo build --manifest-path "$ROOT/Cargo.toml" --profile fast --features ui-test
    fi
    mkdir -p "$D/run" "$D/config/yamusic-rs" "$D/cache"
    chmod 700 "$D/run"
    # Своя копия: следующая сборка не подменит бинарник под работающим стендом.
    install -m755 "$ROOT/target/fast/yamusic-rs" "$D/yamusic-rs"
    python3 - "$D/config/yamusic-rs/config.json" "${STAND_TOKEN_FILE:-}" << 'EOF'
import json, os, sys
path, token_file = sys.argv[1], sys.argv[2]
try:
    cfg = json.load(open(path))
except (OSError, ValueError):
    cfg = {}
# Стенд не обновляется сам и не светится в Discord.
cfg.update({"check_updates": False, "discord_enabled": False})
if token_file:
    cfg["token"] = open(token_file).read().strip()
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w") as f:
    json.dump(cfg, f, ensure_ascii=False, indent=2)
EOF
    local run=("$D/yamusic-rs")
    local extra=()
    if [ "$mode" = kwin ]; then
        run=(kwin_wayland --virtual --no-lockscreen --no-global-shortcuts
            --width "${SIZE%x*}" --height "${SIZE#*x}" --socket stand
            --exit-with-session "$D/yamusic-rs")
        extra=(XDG_SESSION_TYPE=wayland)
    else
        extra=(SLINT_BACKEND=headless-software)
    fi
    env -i HOME="$HOME" PATH="$PATH" LANG="${LANG:-C.UTF-8}" \
        XDG_RUNTIME_DIR="$D/run" XDG_CONFIG_HOME="$D/config" XDG_CACHE_HOME="$D/cache" \
        SLINT_MCP_PORT="$PORT" "${extra[@]}" \
        setsid bash -c 'echo $$ > "$0/sid"; exec dbus-run-session -- "$@"' "$D" "${run[@]}" \
        < /dev/null > "$D/app.log" 2>&1 &
    for _ in $(seq 300); do
        if "$ROOT/tools/ui.py" --port "$PORT" call list_windows 2> /dev/null | grep -q '"index"'; then
            echo "стенд готов ($mode): tools/ui.py --port $PORT shot файл.png; журнал — $D/app.log"
            return 0
        fi
        sleep 0.1
    done
    echo "окно не появилось за 30 с, журнал:" >&2
    tail -20 "$D/app.log" >&2
    stop
    exit 1
}

case "${1:-}" in
    start) start "${2:-kwin}" ;;
    stop) stop ;;
    status)
        if sid="$(ours)"; then pgrep -a -s "$sid"; else echo "стенд не запущен"; fi
        ;;
    log) tail -n "${2:-40}" "$D/app.log" "$D/config/yamusic-rs/log.txt" 2> /dev/null ;;
    *) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
