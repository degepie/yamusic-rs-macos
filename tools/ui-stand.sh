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
# Переменные: STAND_RENDERER (kwin: YAMUSIC_RENDERER приложения, например skia-software), STAND_WAIT (30 с на появление окна), STAND_DIR (по умолчанию target/ui-stand), UI_PORT (7701), STAND_SIZE (1600x1000),
# Вход: STAND_TOKEN=owner — токен рабочего экземпляра из связки ключей (Secret Service),
# STAND_TOKEN_FILE — файл с токеном. Токен кладётся в config.json стенда при каждом запуске
# (без связки ключей приложение держит его там же открытым; stop его оттуда стирает).
# Без них стенд не вошёл в аккаунт. С токеном владельца прослушивания и лайки — его.
# YAMUSIC_API_DRIFT=1 — передать приложению: отчёт о новых полях API в log.txt (tools/ui-stand.sh log).
# STAND_NO_BUILD=1 — не собирать, взять target/ui-test/fast/yamusic-rs как есть.
# Сборка идёт через yb (хелпер удалённой сборки на другой машине), если он есть в PATH; STAND_LOCAL_BUILD=1 — собирать здесь.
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

# Без связки ключей приложение хранит токен в config.json открытым: между запусками он там не лежит.
forget_token() {
    local cfg="$D/config/yamusic-rs/config.json"
    [ -f "$cfg" ] || return 0
    python3 - "$cfg" << 'EOF'
import json, sys
p = sys.argv[1]
c = json.load(open(p))
if c.pop("token", None) is not None:
    json.dump(c, open(p, "w"), ensure_ascii=False, indent=2)
EOF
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
    forget_token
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
        # Своя папка сборки: обычные сборки (fast без фичи, ~/.local/bin) и стенд не подменяют друг друга.
        build=(cargo build --manifest-path "$ROOT/Cargo.toml" --profile fast --features ui-test --target-dir "$ROOT/target/ui-test")
        if [ -z "${STAND_LOCAL_BUILD:-}" ] && command -v yb > /dev/null; then
            yb -C "$ROOT" "${build[@]}"
        else
            "${build[@]}"
        fi
    fi
    mkdir -p "$D/run" "$D/config/yamusic-rs" "$D/cache" "$D/data" "$D/state"
    chmod 700 "$D/run"
    # Шина стенда без автозапуска служб: иначе по запросу приложения поднимаются связка ключей
    # (gnome-keyring с окном пароля, а в нём ждёт и приложение), порталы и прочее.
    cat > "$D/bus.conf" << 'EOF'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF
    # Своя копия: следующая сборка не подменит бинарник под работающим стендом.
    install -m755 "$ROOT/target/ui-test/fast/yamusic-rs" "$D/yamusic-rs"
    local token=""
    if [ "${STAND_TOKEN:-}" = owner ]; then
        local name
        name="$(python3 -c 'import json,os,sys; t=json.load(open(os.path.expanduser("~/.config/yamusic-rs/config.json"))).get("token_sealed",""); sys.exit(0 if t.startswith("keyring:") and print(t[8:]) is None else 1)')" \
            || { echo "в ~/.config/yamusic-rs/config.json нет токена в связке ключей" >&2; exit 1; }
        token="$(secret-tool lookup application yamusic-rs secret "$name")" \
            || { echo "связка ключей не отдала токен (заперта?)" >&2; exit 1; }
    elif [ -n "${STAND_TOKEN_FILE:-}" ]; then
        token="$(cat "$STAND_TOKEN_FILE")"
    fi
    # stop гасит стенд сигналом, и метка gpu-start остаётся: следующий запуск счёл бы, что
    # видеокарта не нарисовала ни кадра, и выключил бы её насовсем.
    rm -f "$D/config/yamusic-rs/gpu-start"
    STAND_SEED_TOKEN="$token" STAND_GPU="$([ "$mode" = kwin ] && echo 1)" python3 - "$D/config/yamusic-rs/config.json" << 'EOF'
import json, os, sys
path = sys.argv[1]
token = os.environ.get("STAND_SEED_TOKEN", "").strip()
try:
    cfg = json.load(open(path))
except (OSError, ValueError):
    cfg = {}
# Стенд не обновляется сам и не светится в Discord; живое пятно волны включено, как у владельца.
cfg.update({"check_updates": False, "discord_enabled": False, "wave_motion": True})
# kwin — отрисовка как у пользователя: на видеокарте.
if os.environ.get("STAND_GPU"):
    cfg["gpu_render"] = True
if token:
    cfg["token"] = token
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
        # STAND_RENDERER=skia-software — программная отрисовка окна, как при выключенной видеокарте.
        [ -n "${STAND_RENDERER:-}" ] && extra+=(YAMUSIC_RENDERER="$STAND_RENDERER")
    else
        extra=(SLINT_BACKEND=headless-software)
    fi
    # Отчёт о новых полях API (crates/core/src/api/drift.rs) — пишет в log.txt стенда.
    [ -n "${YAMUSIC_API_DRIFT:-}" ] && extra+=(YAMUSIC_API_DRIFT="$YAMUSIC_API_DRIFT")
    env -i HOME="$HOME" PATH="$PATH" LANG="${LANG:-C.UTF-8}" \
        XDG_RUNTIME_DIR="$D/run" XDG_CONFIG_HOME="$D/config" XDG_CACHE_HOME="$D/cache" \
        XDG_DATA_HOME="$D/data" XDG_STATE_HOME="$D/state" \
        SLINT_MCP_PORT="$PORT" "${extra[@]}" \
        setsid bash -c 'echo $$ > "$0/sid"; exec dbus-run-session --config-file="$0/bus.conf" -- "$@"' "$D" "${run[@]}" \
        < /dev/null > "$D/app.log" 2>&1 &
    for _ in $(seq $((${STAND_WAIT:-30} * 10))); do
        if "$ROOT/tools/ui.py" --port "$PORT" call list_windows 2> /dev/null | grep -q '"index"'; then
            echo "стенд готов ($mode): tools/ui.py --port $PORT shot файл.png; журнал — $D/app.log"
            return 0
        fi
        sleep 0.1
    done
    echo "окно не появилось за ${STAND_WAIT:-30} с, журнал:" >&2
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
    *) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
