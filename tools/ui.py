#!/usr/bin/env python3
"""Клиент MCP-сервера Slint внутри приложения (сборка с фичей ui-test, стенд tools/ui-stand.sh).

    tools/ui.py [--port N] tools                    список команд сервера
    tools/ui.py shot FILE.png                       снимок окна силами самого приложения
    tools/ui.py tree [N]                            дерево элементов (N — сколько, по умолчанию 400)
    tools/ui.py find ТЕКСТ                          элементы с такой доступной подписью
    tools/ui.py click ТЕКСТ [НОМЕР]                 клик по элементу с подписью (по умолчанию первый)
    tools/ui.py key ТЕКСТ                           нажать и отпустить клавишу/строку
    tools/ui.py call ИМЯ '{"json":"аргументы"}'     любая команда сервера как есть

Окно берётся первое из list_windows. Порт — --port или UI_PORT (по умолчанию 7701).
"""
import base64
import json
import os
import sys
import urllib.request

PORT = int(os.environ.get("UI_PORT", "7701"))
_id = 0


def rpc(method, params=None):
    global _id
    _id += 1
    body = json.dumps({"jsonrpc": "2.0", "id": _id, "method": method, "params": params or {}}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp", body,
        {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        resp = json.loads(r.read())
    if "error" in resp:
        sys.exit(f"ошибка: {resp['error']}")
    return resp["result"]


def call(name, args=None):
    res = rpc("tools/call", {"name": name, "arguments": args or {}})
    if res.get("isError"):
        sys.exit(res["content"][0].get("text", "ошибка"))
    return res["content"]


def text(content):
    for c in content:
        if c["type"] == "text":
            return json.loads(c["text"])
    return None


def window():
    w = text(call("list_windows"))
    handles = w.get("windowHandles") or w.get("window_handles") or []
    if not handles:
        sys.exit("окон нет")
    return handles[0]


def root():
    props = text(call("get_window_properties", {"windowHandle": window()}))
    return props["rootElementHandle"]


def find(label):
    res = text(call("query_element_descendants", {
        "elementHandle": root(),
        "queryStack": [{"matchDescendants": True}, {"matchElementAccessibleLabel": label}],
        "findAll": True,
    }))
    seen, out = set(), []
    for h in (res.get("elementHandles", []) if res else []):
        key = (h["index"], h["generation"])
        if key not in seen:
            seen.add(key)
            out.append(h)
    return out


def main(argv):
    global PORT
    if argv[:1] == ["--port"]:
        PORT, argv = int(argv[1]), argv[2:]
    if not argv:
        sys.exit(__doc__)
    cmd, rest = argv[0], argv[1:]
    rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ui.py", "version": "1"}})
    if cmd == "tools":
        for t in rpc("tools/list")["tools"]:
            print(f"{t['name']}: {t['description'][:110]}")
    elif cmd == "shot":
        for c in call("take_screenshot", {"windowHandle": window(), "imageMimeType": "image/png"}):
            if c["type"] == "image":
                with open(rest[0], "wb") as f:
                    f.write(base64.b64decode(c["data"]))
                print(rest[0])
    elif cmd == "tree":
        print(json.dumps(text(call("get_element_tree", {"elementHandle": root(), "maxElements": int(rest[0]) if rest else 400})), ensure_ascii=False, indent=1))
    elif cmd == "find":
        for h in find(rest[0]):
            print(json.dumps(text(call("get_element_properties", {"elementHandle": h})), ensure_ascii=False))
    elif cmd == "click":
        hs = find(rest[0])
        n = int(rest[1]) if len(rest) > 1 else 0
        if len(hs) <= n:
            sys.exit(f"нет элемента «{rest[0]}» №{n} (нашлось {len(hs)})")
        call("click_element", {"elementHandle": hs[n]})
        print(f"клик: {rest[0]}")
    elif cmd == "key":
        call("dispatch_key_event", {"windowHandle": window(), "text": rest[0], "eventType": "PressAndRelease"})
    elif cmd == "call":
        for c in call(rest[0], json.loads(rest[1]) if len(rest) > 1 else {}):
            print(c["text"] if c["type"] == "text" else f"[{c['type']}]")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
