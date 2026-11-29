#!/usr/bin/env python3
"""Diagrams for the oracle-p2p README: 4 pictures x (en, ru) x (light, dark) -> PNG via headless chromium."""
import os, subprocess, sys, html

OUT = sys.argv[1] if len(sys.argv) > 1 else "/root/oracle-p2p-pub/docs/img"
WORK = os.path.dirname(os.path.abspath(__file__)) + "/html"
os.makedirs(WORK, exist_ok=True)
os.makedirs(OUT, exist_ok=True)

THEMES = {
    "light": dict(card="#f6f8fa", ink="#1f2328", ink2="#3d444d", muted="#59636e", line="#d1d9e0", box="#ffffff",
                  api="#d9480f", api_soft="#fff0e6", p2p="#3b5bdb", p2p_soft="#e9eeff", ok="#1a7f37", ok_soft="#e3f4e8",
                  no="#cf222e", no_soft="#ffebe9", bar="#e4e8ee", band="#eef1f5"),
    "dark": dict(card="#161b22", ink="#e6edf3", ink2="#c9d1d9", muted="#9198a1", line="#3d444d", box="#0d1117",
                 api="#ff8a4c", api_soft="#3a2415", p2p="#8ea6ff", p2p_soft="#1b2447", ok="#3fb950", ok_soft="#12301c",
                 no="#ff7b72", no_soft="#3c1618", bar="#2a313b", band="#1d232c"),
}

FONTS = ('<link rel="preconnect" href="https://fonts.googleapis.com">'
         '<link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:wght@500;700&display=block" rel="stylesheet">')
SANS = "'Inter','DejaVu Sans',sans-serif"
MONO = "'JetBrains Mono','DejaVu Sans Mono',monospace"

T = {
 "en": {
  "rest_path": "REST · POST /transactions — still sent as before, as a fallback",
  "oracle": "Oracle", "oracle_1": "builds and signs", "oracle_2": "the transaction",
  "client_1": "one more peer", "client_2": "for your node",
  "node": "Your Ergo node", "node_1": "queues the tx while", "node_2": "it applies a block",
  "bytes": "tx bytes · UDP", "back1": "accepted / expired",
  "p2p": "P2P · port 9030", "back2": "echo Inv = accepted",
  "net": "Ergo network · miners", "net_1": "the node relays the tx to ~100 peers",
  "leg_p2p": "P2P (new)", "leg_rest": "REST (as before)",
  # doors
  "api_h": "REST API — the front desk", "p2p_h": "P2P — how nodes talk to each other",
  "api_1": "<b>POST /transactions</b> with the signed tx",
  "api_2": "The node checks it <b>at once</b> against the state it has right now",
  "api_3": "Answer: accepted or rejected. <b>No queue</b> — a rejection is final, you send again",
  "api_r": "At a block boundary the state is still one block old → <b>rejected</b>",
  "p2p_1": "Peer: <b>Inv</b> — “I have transaction X”",
  "p2p_2": "Node: <b>RequestModifier</b> — “send me X”",
  "p2p_3": "Peer: <b>Modifiers</b> — the bytes. The node <b>queues</b> X and checks it as soon as it is free",
  "p2p_r": "At a block boundary X waits in the queue → checked against the <b>new</b> state",
  # timeline
  "tl_title": "Real block 1 927 225 · 29 Nov 2026 · milliseconds after the header",
  "lane_node": "Node", "lane_rest": "Refresh via REST", "lane_p2p": "Refresh via P2P",
  "hdr": "header + body", "applying": "applying the block — transaction checks wait",
  "free": "free: takes its queue", "applied": "block applied · +190 ms",
  "post": "POST · +52 ms", "old": "checked against the old state",
  "rej": "rejected: scripts", "retry": "retry: double spend",
  "queued": "came over P2P · waits in the queue", "acc": "accepted first",
  "relay": "in the mempool · relayed to peers", "ms": "ms",
  # sequence
  "s_oracle": "Oracle", "s_client": "oracle-p2p", "s_node": "Ergo node",
  "hs": "Handshake (raw, once)", "hs2": "Handshake",
  "gp": "GetPeers every 180 s — keep-alive",
  "band": "new block: header → body → state apply",
  "n_closed1": "tx Invs ignored", "n_closed2": "until the body is in",
  "job": "UDP job {tx_bytes_hex, …}",
  "inv": "Inv(tx id) — repeated every 20–50 ms", "req": "RequestModifier(tx id) · +1 ms",
  "mod": "Modifiers(tx bytes)", "n_val1": "queued, checked", "n_val2": "after the block",
  "echo": "Inv(tx id) to all peers = accepted · +8 ms", "done": "{\"outcome\": \"accepted\"}",
 },
 "ru": {
  "rest_path": "REST · POST /transactions — отправляется как раньше, запасной путь",
  "oracle": "Оракул", "oracle_1": "собирает", "oracle_2": "и подписывает tx",
  "client_1": "ещё один участник", "client_2": "сети для ноды",
  "node": "Ваша нода Ergo", "node_1": "ставит tx в очередь,", "node_2": "пока применяет блок",
  "bytes": "байты tx · UDP", "back1": "принято / нет",
  "p2p": "P2P · порт 9030", "back2": "эхо Inv = принято",
  "net": "Сеть Ergo · майнеры", "net_1": "нода рассылает tx ~100 соседям",
  "leg_p2p": "P2P (новое)", "leg_rest": "REST (как раньше)",
  "api_h": "REST API — окошко для своих", "p2p_h": "P2P — разговор нод между собой",
  "api_1": "<b>POST /transactions</b> с подписанной транзакцией",
  "api_2": "Нода <b>сразу</b> проверяет её по тому состоянию, что есть сейчас",
  "api_3": "Ответ: принято или отказ. <b>Очереди нет</b> — отказ окончательный, отправляй снова",
  "api_r": "На границе блока состояние ещё старое → <b>отказ</b>",
  "p2p_1": "Участник: <b>Inv</b> — «у меня есть транзакция X»",
  "p2p_2": "Нода: <b>RequestModifier</b> — «пришли X»",
  "p2p_3": "Участник: <b>Modifiers</b> — байты. Нода ставит X <b>в очередь</b> и проверяет, как только освободится",
  "p2p_r": "На границе блока X ждёт в очереди → проверка по <b>новому</b> состоянию",
  "tl_title": "Настоящий блок 1 927 225 · 29 ноября 2026 · миллисекунды от заголовка",
  "lane_node": "Нода", "lane_rest": "Сбор через REST", "lane_p2p": "Сбор через P2P",
  "hdr": "заголовок + тело", "applying": "применяет блок — проверки транзакций ждут",
  "free": "свободна: берёт очередь", "applied": "блок применён · +190 мс",
  "post": "POST · +52 мс", "old": "проверка по старому состоянию",
  "rej": "отказ: скрипт", "retry": "повтор: двойная трата",
  "queued": "пришёл по P2P · ждёт в очереди", "acc": "принят первым",
  "relay": "в мемпуле · разослан соседям", "ms": "мс",
  "s_oracle": "Оракул", "s_client": "oracle-p2p", "s_node": "Нода Ergo",
  "hs": "Handshake (один раз)", "hs2": "Handshake",
  "gp": "GetPeers раз в 180 с — признак жизни",
  "band": "новый блок: заголовок → тело → применение",
  "n_closed1": "Inv транзакций", "n_closed2": "не берёт, пока нет тела",
  "job": "UDP-задание {tx_bytes_hex, …}",
  "inv": "Inv(id tx) — повтор каждые 20–50 мс", "req": "RequestModifier(id tx) · +1 мс",
  "mod": "Modifiers(байты tx)", "n_val1": "в очереди, проверка", "n_val2": "после блока",
  "echo": "Inv(id tx) всем соседям = принято · +8 мс", "done": "{\"outcome\": \"accepted\"}",
 },
}


def page(w, h, body, c):
    return f"""<!doctype html><html><head><meta charset="utf-8">{FONTS}<style>
html,body{{margin:0;padding:0;background:transparent;width:{w}px;height:{h}px;overflow:hidden}}
body{{font-family:{SANS};color:{c['ink']};-webkit-font-smoothing:antialiased}}
svg text{{font-family:{SANS}}} .mono{{font-family:{MONO}}}
</style></head><body>{body}</body></html>"""


def markers(c):
    out = "<defs>"
    for name in ("p2p", "api", "muted", "ink2", "ok"):
        out += (f'<marker id="a-{name}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" '
                f'orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="{c[name]}"/></marker>')
    return out + "</defs>"


def tx(x, y, s, c, size=13.5, color="ink", weight=400, anchor="middle", cls="", knock=False):
    k = f' stroke="{c["card"]}" stroke-width="8" stroke-linejoin="round" paint-order="stroke"' if knock else ""
    return (f'<text x="{x}" y="{y}" font-size="{size}" fill="{c[color]}" font-weight="{weight}" '
            f'text-anchor="{anchor}" class="{cls}"{k}>{html.escape(s)}</text>')


def overview(t, c):
    W, H = 900, 350
    s = [f'<svg width="{W}" height="{H}" xmlns="http://www.w3.org/2000/svg">', markers(c),
         f'<rect x="0" y="0" width="{W}" height="{H}" rx="18" fill="{c["card"]}"/>']
    # REST fallback path over the top
    s.append(f'<path d="M110,90 V48 H790 V86" fill="none" stroke="{c["api"]}" stroke-width="2" '
             f'stroke-dasharray="7 6" marker-end="url(#a-api)"/>')
    s.append(tx(450, 53, t["rest_path"], c, 13.5, "api", 500).replace("<text ", f'<text stroke="{c["card"]}" stroke-width="14" paint-order="stroke" ', 1))
    boxes = [(20, "box", "line", t["oracle"], "ink", "", t["oracle_1"], t["oracle_2"]),
             (360, "p2p_soft", "p2p", "oracle-p2p", "p2p", "mono", t["client_1"], t["client_2"]),
             (700, "box", "line", t["node"], "ink", "", t["node_1"], t["node_2"])]
    for x, fill, stroke, title, tcol, cls, l1, l2 in boxes:
        s.append(f'<rect x="{x}" y="90" width="180" height="120" rx="14" fill="{c[fill]}" stroke="{c[stroke]}" stroke-width="1.5"/>')
        s.append(tx(x + 90, 128, title, c, 17.5, tcol, 700, cls=cls))
        s.append(tx(x + 90, 160, l1, c, 13.5, "muted"))
        s.append(tx(x + 90, 180, l2, c, 13.5, "muted"))
    for x0, x1, top, back in ((200, 360, t["bytes"], t["back1"]), (540, 700, t["p2p"], t["back2"])):
        mid = (x0 + x1) / 2
        s.append(f'<line x1="{x0+4}" y1="140" x2="{x1-4}" y2="140" stroke="{c["p2p"]}" stroke-width="2.6" marker-end="url(#a-p2p)"/>')
        s.append(tx(mid, 130, top, c, 13, "ink2", 600))
        s.append(f'<line x1="{x1-4}" y1="170" x2="{x0+4}" y2="170" stroke="{c["muted"]}" stroke-width="1.6" '
                 f'stroke-dasharray="4 4" marker-end="url(#a-muted)"/>')
        s.append(tx(mid, 190, back, c, 12.5, "muted"))
    s.append(f'<line x1="790" y1="212" x2="790" y2="258" stroke="{c["p2p"]}" stroke-width="2.6" marker-end="url(#a-p2p)"/>')
    s.append(f'<rect x="520" y="262" width="360" height="66" rx="14" fill="{c["box"]}" stroke="{c["line"]}" stroke-width="1.5"/>')
    s.append(tx(700, 290, t["net"], c, 15.5, "ink", 700))
    s.append(tx(700, 313, t["net_1"], c, 13, "muted"))
    s.append(f'<line x1="26" y1="286" x2="62" y2="286" stroke="{c["p2p"]}" stroke-width="2.6"/>')
    s.append(tx(74, 291, t["leg_p2p"], c, 13, "ink2", 500, "start"))
    s.append(f'<line x1="26" y1="314" x2="62" y2="314" stroke="{c["api"]}" stroke-width="2" stroke-dasharray="7 6"/>')
    s.append(tx(74, 319, t["leg_rest"], c, 13, "ink2", 500, "start"))
    s.append("</svg>")
    return W, H, "".join(s)


def doors(t, c):
    W, H = 900, 392
    def col(cls, head, steps, result, rcls):
        items = ""
        for i, st in enumerate(steps, 1):
            items += f'<div class="st"><span class="n {cls}">{i}</span><span>{st}</span></div>'
            if i < len(steps):
                items += '<div class="ar">↓</div>'
        return (f'<div class="col {cls}"><div class="h {cls}">{head}</div>{items}'
                f'<div class="r {rcls}">{result}</div></div>')
    css = f"""<style>
.card{{width:{W}px;height:{H}px;box-sizing:border-box;border-radius:18px;background:{c['card']};padding:22px;display:grid;grid-template-columns:1fr 1fr;gap:18px}}
.col{{border-radius:14px;padding:16px 16px 14px;display:flex;flex-direction:column;gap:6px}}
.col.api{{background:{c['api_soft']}}} .col.p2p{{background:{c['p2p_soft']}}}
.h{{font-weight:700;font-size:17px;margin-bottom:6px}} .h.api{{color:{c['api']}}} .h.p2p{{color:{c['p2p']}}}
.st{{display:flex;gap:10px;align-items:flex-start;background:{c['box']};border-radius:10px;padding:9px 12px;font-size:14px;line-height:1.4;color:{c['ink2']}}}
.st b{{color:{c['ink']};font-weight:600}}
.n{{flex:none;width:22px;height:22px;border-radius:50%;color:#fff;font-weight:700;font-size:12.5px;display:flex;align-items:center;justify-content:center;margin-top:0}}
.n.api{{background:{c['api']}}} .n.p2p{{background:{c['p2p']}}}
.ar{{text-align:center;color:{c['muted']};font-size:13px;line-height:1}}
.r{{margin-top:auto;border-radius:10px;padding:10px 12px;font-size:14px;line-height:1.4}}
.r.no{{background:{c['no_soft']};color:{c['ink2']}}} .r.no b{{color:{c['no']}}}
.r.ok{{background:{c['ok_soft']};color:{c['ink2']}}} .r.ok b{{color:{c['ok']}}}
</style>"""
    body = css + '<div class="card">' + col("api", t["api_h"], [t["api_1"], t["api_2"], t["api_3"]], t["api_r"], "no") \
        + col("p2p", t["p2p_h"], [t["p2p_1"], t["p2p_2"], t["p2p_3"]], t["p2p_r"], "ok") + "</div>"
    return W, H, body


def timeline(t, c):
    W, H = 900, 372
    X0, PX = 190, 660 / 300

    def X(ms):
        return X0 + ms * PX
    yN, yR, yP, yA = 112, 196, 280, 330
    s = [f'<svg width="{W}" height="{H}" xmlns="http://www.w3.org/2000/svg">', markers(c),
         f'<rect x="0" y="0" width="{W}" height="{H}" rx="18" fill="{c["card"]}"/>',
         tx(24, 34, t["tl_title"], c, 14, "muted", 500, "start")]
    for y, lab in ((yN, t["lane_node"]), (yR, t["lane_rest"]), (yP, t["lane_p2p"])):
        s.append(tx(24, y + 5, lab, c, 14.5, "ink", 600, "start"))
        s.append(f'<line x1="{X(0)}" y1="{y}" x2="{X(300)}" y2="{y}" stroke="{c["line"]}" stroke-width="1"/>')
    # guide at +190
    s.append(f'<line x1="{X(190)}" y1="66" x2="{X(190)}" y2="{yA}" stroke="{c["ok"]}" stroke-width="1.4" stroke-dasharray="3 4"/>')
    s.append(tx(X(190), 60, t["applied"], c, 13, "ok", 600))
    # node lane
    s.append(f'<path d="M{X(0)},{yN-8} l7,8 l-7,8 l-7,-8 z" fill="{c["ink2"]}"/>')
    s.append(tx(X(0) - 4, yN - 18, t["hdr"], c, 12.5, "muted", 500, "start"))
    s.append(f'<rect x="{X(4)}" y="{yN-13}" width="{X(190)-X(4)}" height="26" rx="7" fill="{c["bar"]}"/>')
    s.append(tx((X(4) + X(190)) / 2, yN + 5, t["applying"], c, 13, "ink2", 500))
    s.append(f'<rect x="{X(190)+3}" y="{yN-13}" width="{X(300)-X(190)-3}" height="26" rx="7" fill="{c["ok_soft"]}"/>')
    s.append(tx((X(190) + X(300)) / 2, yN + 5, t["free"], c, 13, "ok", 600))
    # REST lane
    s.append(f'<line x1="{X(52)}" y1="{yR}" x2="{X(190)-10}" y2="{yR}" stroke="{c["api"]}" stroke-width="2" stroke-dasharray="5 5"/>')
    s.append(f'<circle cx="{X(52)}" cy="{yR}" r="6.5" fill="{c["api"]}"/>')
    s.append(tx(X(52), yR - 16, t["post"], c, 12.5, "api", 600))
    s.append(tx((X(52) + X(190)) / 2 + 14, yR - 9, t["old"], c, 12.5, "muted"))
    for ms, lab in ((190, t["rej"]), (259, t["retry"])):
        x = X(ms)
        s.append(f'<circle cx="{x}" cy="{yR}" r="10" fill="{c["no_soft"]}" stroke="{c["no"]}" stroke-width="1.6"/>')
        s.append(f'<path d="M{x-4},{yR-4} L{x+4},{yR+4} M{x+4},{yR-4} L{x-4},{yR+4}" stroke="{c["no"]}" stroke-width="2" stroke-linecap="round"/>')
        s.append(tx(x, yR + 30, lab, c, 12.5, "no", 600, knock=True))
    s.append(f'<line x1="{X(190)+10}" y1="{yR}" x2="{X(259)-10}" y2="{yR}" stroke="{c["api"]}" stroke-width="2" stroke-dasharray="5 5"/>')
    # P2P lane
    s.append(f'<rect x="{X(48)}" y="{yP-13}" width="{X(190)-10-X(48)}" height="26" rx="7" fill="{c["p2p_soft"]}" stroke="{c["p2p"]}" stroke-width="1.2"/>')
    s.append(tx((X(48) + X(190) - 10) / 2, yP + 5, t["queued"], c, 13, "p2p", 600))
    x = X(190)
    s.append(f'<circle cx="{x}" cy="{yP}" r="10" fill="{c["ok_soft"]}" stroke="{c["ok"]}" stroke-width="1.6"/>')
    s.append(f'<path d="M{x-4.5},{yP} L{x-1},{yP+4} L{x+5},{yP-4}" fill="none" stroke="{c["ok"]}" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>')
    s.append(tx(x, yP + 30, t["acc"], c, 12.5, "ok", 600, knock=True))
    s.append(f'<line x1="{x+12}" y1="{yP}" x2="{X(300)-2}" y2="{yP}" stroke="{c["p2p"]}" stroke-width="2.4" marker-end="url(#a-p2p)"/>')
    s.append(tx((x + X(300)) / 2 + 6, yP - 10, t["relay"], c, 12.5, "p2p", 500))
    # axis
    s.append(f'<line x1="{X(0)}" y1="{yA}" x2="{X(300)}" y2="{yA}" stroke="{c["muted"]}" stroke-width="1"/>')
    for ms in range(0, 301, 50):
        s.append(f'<line x1="{X(ms)}" y1="{yA}" x2="{X(ms)}" y2="{yA+5}" stroke="{c["muted"]}" stroke-width="1"/>')
        s.append(tx(X(ms), yA + 21, f"{ms}" + (f" {t['ms']}" if ms == 300 else ""), c, 12, "muted"))
    s.append("</svg>")
    return W, H, "".join(s)


def sequence(t, c):
    W, H = 900, 548
    xo, xc, xn = 110, 430, 720
    s = [f'<svg width="{W}" height="{H}" xmlns="http://www.w3.org/2000/svg">', markers(c),
         f'<rect x="0" y="0" width="{W}" height="{H}" rx="18" fill="{c["card"]}"/>']
    for x, lab, fill, stroke, col, cls in ((xo, t["s_oracle"], "box", "line", "ink", ""),
                                           (xc, t["s_client"], "p2p_soft", "p2p", "p2p", "mono"),
                                           (xn, t["s_node"], "box", "line", "ink", "")):
        s.append(f'<line x1="{x}" y1="64" x2="{x}" y2="{H-22}" stroke="{c["line"]}" stroke-width="1.5" stroke-dasharray="2 5"/>')
        s.append(f'<rect x="{x-80}" y="22" width="160" height="42" rx="12" fill="{c[fill]}" stroke="{c[stroke]}" stroke-width="1.5"/>')
        s.append(tx(x, 49, lab, c, 15.5, col, 700, cls=cls))

    def msg(y, x0, x1, label, color="p2p", width=2.2, dash=None, lcol="ink2", weight=500):
        d = f' stroke-dasharray="{dash}"' if dash else ""
        off = 5 if x1 > x0 else -5
        s.append(f'<line x1="{x0}" y1="{y}" x2="{x1-off}" y2="{y}" stroke="{c[color]}" stroke-width="{width}"{d} marker-end="url(#a-{color})"/>')
        s.append(tx((x0 + x1) / 2, y - 9, label, c, 13, lcol, weight))

    msg(104, xc, xn, t["hs"], "muted", 1.6)
    msg(140, xn, xc, t["hs2"], "muted", 1.6, "4 4")
    msg(182, xc, xn, t["gp"], "muted", 1.6)
    # block band
    s.append(f'<rect x="16" y="204" width="{W-32}" height="34" rx="10" fill="{c["band"]}"/>')
    s.append(tx(W / 2 - 40, 226, t["band"], c, 13, "muted", 600))
    s.append(tx(xn + 18, 262, t["n_closed1"], c, 12, "muted", 500, "start"))
    s.append(tx(xn + 18, 278, t["n_closed2"], c, 12, "muted", 500, "start"))
    msg(282, xo, xc, t["job"], "p2p", 2.2, None, "ink2", 600)
    # repeated Invs: two faint, one solid
    for i, y in enumerate((314, 322)):
        s.append(f'<line x1="{xc}" y1="{y}" x2="{xn-5}" y2="{y}" stroke="{c["p2p"]}" stroke-width="1.4" opacity="0.35"/>')
    msg(334, xc, xn, "", "p2p", 2.6)
    s.append(tx((xc + xn) / 2, 304, t["inv"], c, 13, "ink", 600))
    msg(380, xn, xc, t["req"], "ink2", 1.8)
    msg(424, xc, xn, t["mod"], "p2p", 2.6, None, "ink", 600)
    s.append(f'<rect x="{xn-7}" y="430" width="14" height="40" rx="4" fill="{c["ok_soft"]}" stroke="{c["ok"]}" stroke-width="1.4"/>')
    s.append(tx(xn + 18, 446, t["n_val1"], c, 12, "ok", 600, "start"))
    s.append(tx(xn + 18, 462, t["n_val2"], c, 12, "ok", 600, "start"))
    msg(492, xn, xc, t["echo"], "ok", 2.4, None, "ok", 600)
    msg(526, xc, xo, t["done"], "ok", 2, "5 4", "ok", 600)
    s.append("</svg>")
    return W, H, "".join(s)



PIPE = {
 "en": dict(t1="tip L−2", t2="header L−1", t3="body of L−1", t4="at once",
   b1="Prepare", b1a="build and sign the", b1b="refresh in advance", b1c="chain + mempool prices",
   b2="Block L−1 seen", b2a="node log line", b2b="or the header poll", b2c="checked every 20–50 ms",
   b3="Check", b3a="against block L−1", k1="same: keep the bytes", k2="differs: rebuild, sign",
   b4="Send", s1="P2P → our node", s2="REST → our node", s3="REST → its peers",
   fair="Fair: every valid price confirmed by block L−1 goes in; none that is only in the mempool.",
   fee="Fee: never raised."),
 "ru": dict(t1="вершина L−2", t2="заголовок L−1", t3="тело блока L−1", t4="сразу",
   b1="Заготовка", b1a="собрать и подписать", b1b="сбор заранее", b1c="цены цепочки + мемпула",
   b2="Блок L−1 виден", b2a="строка в журнале ноды", b2b="или опрос заголовков", b2c="каждые 20–50 мс",
   b3="Сверка", b3a="с блоком L−1", k1="совпало: те же байты", k2="нет: пересобрать",
   b4="Отправка", s1="P2P → наша нода", s2="REST → наша нода", s3="REST → её соседи",
   fair="Честно: в сбор идёт каждая годная цена, подтверждённая блоком L−1; только из мемпула — нет.",
   fee="Комиссия не поднимается."),
}


def pipeline(t, c):
    lang = "ru" if t is T["ru"] else "en"
    q = PIPE[lang]
    W, H = 900, 352
    s = [f'<svg width="{W}" height="{H}" xmlns="http://www.w3.org/2000/svg">', markers(c),
         f'<rect x="0" y="0" width="{W}" height="{H}" rx="18" fill="{c["card"]}"/>']
    xs = [20, 245, 470, 695]
    for x, lab in zip(xs, (q["t1"], q["t2"], q["t3"], q["t4"])):
        s.append(tx(x + 92, 38, lab, c, 12.5, "muted", 600))
    s.append(f'<line x1="40" y1="50" x2="860" y2="50" stroke="{c["line"]}" stroke-width="1.2"/>')
    for x in xs:
        s.append(f'<circle cx="{x+92}" cy="50" r="4" fill="{c["muted"]}"/>')
    for i, x in enumerate(xs):
        hl = i == 3
        s.append(f'<rect x="{x}" y="66" width="185" height="182" rx="14" fill="{c["p2p_soft"] if hl else c["box"]}" '
                 f'stroke="{c["p2p"] if hl else c["line"]}" stroke-width="1.5"/>')
        if i < 3:
            s.append(f'<line x1="{x+189}" y1="157" x2="{x+221}" y2="157" stroke="{c["ink2"]}" stroke-width="2" marker-end="url(#a-ink2)"/>')
    for x, ttl, a, b, cc in ((20, q["b1"], q["b1a"], q["b1b"], q["b1c"]), (245, q["b2"], q["b2a"], q["b2b"], q["b2c"])):
        s.append(tx(x + 92, 100, ttl, c, 16, "ink", 700))
        s.append(tx(x + 92, 134, a, c, 13, "ink2"))
        s.append(tx(x + 92, 154, b, c, 13, "ink2"))
        s.append(tx(x + 92, 196, cc, c, 12, "muted"))
    x = 470
    s.append(tx(x + 92, 100, q["b3"], c, 16, "ink", 700))
    s.append(tx(x + 92, 124, q["b3a"], c, 13, "ink2"))
    for j, (lab, col, soft) in enumerate(((q["k1"], "ok", "ok_soft"), (q["k2"], "api", "api_soft"))):
        y = 146 + j * 42
        s.append(f'<rect x="{x+12}" y="{y}" width="161" height="32" rx="8" fill="{c[soft]}"/>')
        s.append(tx(x + 92, y + 21, lab, c, 12.5, col, 600))
    x = 695
    s.append(tx(x + 92, 100, q["b4"], c, 16, "p2p", 700))
    for j, (lab, col) in enumerate(((q["s1"], "p2p"), (q["s2"], "api"), (q["s3"], "muted"))):
        y = 120 + j * 40
        s.append(f'<rect x="{x+12}" y="{y}" width="161" height="32" rx="8" fill="{c["box"]}"/>')
        s.append(f'<rect x="{x+12}" y="{y}" width="5" height="32" rx="2" fill="{c[col]}"/>')
        s.append(tx(x + 26, y + 21, lab, c, 12.5, "ink", 600, "start"))
    s.append(f'<rect x="20" y="266" width="860" height="66" rx="14" fill="{c["ok_soft"]}"/>')
    s.append(tx(40, 293, q["fair"], c, 13.5, "ink", 600, "start"))
    s.append(tx(40, 316, q["fee"], c, 13, "ok", 600, "start"))
    s.append("</svg>")
    return W, H, "".join(s)


DIAGRAMS = {"overview": overview, "doors": doors, "timeline": timeline, "sequence": sequence, "pipeline": pipeline}
only = sys.argv[2:] if len(sys.argv) > 2 else list(DIAGRAMS)
for name in only:
    for lang in ("en", "ru"):
        for theme, c in THEMES.items():
            w, h, body = DIAGRAMS[name](T[lang], c)
            src = f"{WORK}/{name}-{lang}-{theme}.html"
            open(src, "w").write(page(w, h, body, c))
            png = f"{OUT}/{name}-{lang}-{theme}.png"
            subprocess.run(["timeout", "90", "chromium-browser", "--headless", "--no-sandbox", "--disable-gpu",
                            "--hide-scrollbars", "--force-device-scale-factor=2", "--default-background-color=00000000",
                            f"--window-size={w},{h}", "--virtual-time-budget=6000", f"--screenshot={png}",
                            "file://" + src], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
            print(png, os.path.getsize(png) if os.path.exists(png) else "MISSING")
