#!/usr/bin/env python3
"""Deterministic static site, SEO, and GEO generator for station-suite."""

from __future__ import annotations

import argparse
import html
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
CHANGELOG = ROOT / "CHANGELOG.md"

REPO = "station-suite"
VERSION = "0.9.2"
PUBLISHED_DATE = "2026-12-17"
RELEASE_DATE = "2027-01-02"
ORIGIN = "https://websanya.github.io"
BASE_URL = f"{ORIGIN}/{REPO}/"
RU_URL = f"{ORIGIN}/{REPO}/ru/"
GH_URL = f"https://github.com/websanya/{REPO}"
RELATED_EN = f"{ORIGIN}/station-panel/"
RELATED_RU = f"{ORIGIN}/station-panel/ru/"

PERSON_ID = "https://websanya.ru/#/schema/person/d2396e7429f1981ab0b746873ae3a117"
PERSON_SAME_AS = [
    "https://github.com/websanya",
    "https://t.me/websanya",
    "https://habr.com/ru/users/websanya/",
    "https://contacts.usetech.ru/websanya/",
]

CSP = (
    "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; "
    "img-src 'self' data:; object-src 'none'; base-uri 'self'; form-action 'none';"
)


def nbsp_ru(text: str) -> str:
    """Bind hanging Russian single-letter prepositions in visible HTML body."""
    return re.sub(r"(^|[\s(«])([вксоуиаяВКСОУИАЯ])\s+", lambda m: f"{m.group(1)}{m.group(2)}\u00A0", text)


CONTENT = {
    "en": {
        "lang": "en",
        "locale": "en_US",
        "alt_locale": "ru_RU",
        "url": BASE_URL,
        "alt_url": RU_URL,
        "md_url": f"{BASE_URL}index.md",
        "og_image": f"{BASE_URL}og-image.png",
        "og_alt": "station-suite Rust hardware daemon and MCP server for rooted Linux smart speakers",
        "title": "station-suite | Rust daemon and MCP server for smart speakers",
        "description": "Rust daemon and 12-tool MCP server with M3U8 radio and RU/EN voice for rooted Yandex Station Midi (cucumber) and Lite 2 (plum).",
        "eyebrow": f"Rust workspace · v{VERSION}",
        "h1": "Rust control plane and MCP server for rooted smart speakers",
        "lead": (
            "station-suite splits speaker automation in two. A 1.2 MB static binary on the device owns "
            "the LED ring, 7-segment clock, and proximity sensor, while a server-side MCP daemon handles "
            "news digests, weather, persistent fired reminders, Adult/Child speaker profiles in SQLite, "
            "a bilingual RU/EN /v1/voice webhook route, a multilingual M3U8 radio engine with Child "
            "isolation, and the optional Telegram remote alongside the 12-tool MCP server."
        ),
        "cta_gh": "View on GitHub",
        "cta_install": "Build and deploy",
        "disclaimer": (
            "Tested on rooted Yandex Station Midi (cucumber) and Station Lite 2 (plum). Not affiliated "
            "with or endorsed by Yandex. Assumes you already have root access; no rooting guides or "
            "vendor firmware are included."
        ),
        "nav_home": "All projects",
        "nav_ru": "Русский",
        "nav_en": "EN",
        "theme_dark": "Dark",
        "theme_light": "Light",
        "copy": "Copy",
        "copied": "Copied",
        "sec_arch": "Four crates, clear split",
        "cards": [
            (
                "station-hw",
                "Zero-tokio static aarch64-musl binary (~1.2 MB). Drives RGB rings, 4-digit 7-segment clock, nightlight, sunrise ramps, and proximity gestures with fail-closed auth.",
            ),
            (
                "station-companion-mcp",
                "Streamable HTTP MCP server exposing 12 tools (10 for Child), a bilingual RU/EN /v1/voice webhook route, and Adult/Child speaker profiles in SQLite. Covers a multilingual M3U8 radio catalog with radio_list and radio_now, Child radio isolation, Radio Browser for Adult, FeedKind::MtprotoRss feeds with Bearer auth and voice text cleanup, persistent fired reminders synced with the station-hw hand-wave ack gesture, multi-source RSS/Atom digests, Open-Meteo weather/AQI, morning briefings, and Telegram remote buttons for ack, snooze, and profile switch.",
            ),
            (
                "station-protocol",
                "Strongly-typed wire commands, priority arbitration rules, and TOML hardware profiles (cucumber.toml, plum.toml).",
            ),
            (
                "station-telemetry",
                "Structured JSON logs, /healthz, /readyz, and Prometheus /metrics shared across daemons.",
            ),
        ],
        "sec_clock": "Clock and ambient weather cycle",
        "clock_p": (
            "During daytime hours, station-hw rotates 20 seconds of stock time, 5 seconds of outdoor "
            "temperature, and 5 seconds of feels-like temperature with a blinking degree LED whenever "
            "the gap reaches 2°C. If European AQI crosses your threshold, a 5-second smog frame (such as "
            "A 55) appears without the degree sign. Before drawing, the daemon snapshots live LED "
            "brightness and checks two consecutive ticks for stability so volume changes and timers are "
            "never overwritten. Inside quiet night hours (23:00-07:00), the display stays on static time."
        ),
        "sec_hw": "Verified hardware matrix",
        "hw_headers": ["Model", "Codename", "Display", "Sensors", "Status"],
        "hw_rows": [
            ["Yandex Station Midi", "cucumber", "24-LED ring, 6-LED logo, 4-digit clock (aw21036)", "LTR-308 lux, AW96105 proximity", "Verified daily"],
            ["Yandex Station Lite 2", "plum", "12-LED ring, 4-digit 36-segment clock", "Ambient light", "Verified daily"],
        ],
        "sec_install": "Build and verify",
        "install_cmd": (
            "cargo test --workspace --locked\n"
            "cargo test -p station-companion-mcp --no-default-features --locked\n\n"
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \\\n"
            "  cargo build --release --locked --target aarch64-unknown-linux-musl -p station-hw"
        ),
        "sec_faq": "Frequently asked questions",
        "faqs": [
            (
                "Does station-suite include rooting instructions or firmware?",
                "No. It assumes you already have a root shell on your speaker and ships zero vendor files or firmware images.",
            ),
            (
                "Can I run station-companion-mcp without Telegram?",
                "Yes. The telegram Cargo feature is optional (teloxide 0.17.0 and tg-raw v0.4.0) and stays dormant unless TELEGRAM_BOT_TOKEN is set. It adds the pager and colored inline buttons for reminders and speaker profiles.",
            ),
            (
                "How does it stay safe when exposed on a LAN or VPN?",
                "Both daemons bind 127.0.0.1 by default and refuse to start on non-loopback addresses without bearer tokens. RSS and Telegram content is wrapped in per-call nonce delimiters before reaching an LLM.",
            ),
        ],
        "footer_author": "Alexander Goncharov (websanya)",
        "footer_related": "Related project: station-panel",
        "footer_license": "MIT OR Apache-2.0",
        "feature_list": [
            "Zero-tokio static aarch64-musl on-device hardware daemon",
            "20s/5s/5s ambient clock, outdoor temp, feels-like, and European AQI display cycle",
            "12-tool Streamable HTTP MCP server (10 for Child) with Adult/Child speaker profiles and bilingual RU/EN /v1/voice and /v1/voice/{station} routes",
            "Multilingual M3U8 radio catalog with radio_list, radio_now, and Child radio isolation",
            "MtprotoRss feeds with Bearer auth and voice text cleanup",
            "Persistent fired reminders synced with the station-hw hand-wave ack gesture",
            "Optional Telegram remote buttons (ack, snooze, profile switch) behind a Cargo feature flag",
            "Fail-closed bearer authentication and Prometheus /metrics",
        ],
        "breadcrumb_home": "websanya Open Source",
    },
    "ru": {
        "lang": "ru",
        "locale": "ru_RU",
        "alt_locale": "en_US",
        "url": RU_URL,
        "alt_url": BASE_URL,
        "md_url": f"{RU_URL}index.md",
        "og_image": f"{BASE_URL}og-image-ru.png",
        "og_alt": "station-suite, Rust-демон и MCP-сервер для рутованных умных колонок на Linux",
        "title": "station-suite | Rust-демон и MCP-сервер для умных колонок",
        "description": "Rust-демон и MCP-сервер с 12 инструментами, M3U8-радио и голосом RU/EN для рутованных Яндекс Станции Миди (cucumber) и Лайт 2 (plum).",
        "eyebrow": f"Rust workspace · v{VERSION}",
        "h1": "Rust-демон и MCP-сервер для рутованных умных колонок",
        "lead": (
            "station-suite делит автоматизацию колонки на две части. Статический бинарник на 1,2 МБ "
            "прямо на устройстве управляет кольцом, 7-сегментными часами и датчиком приближения, а "
            "серверный MCP-контур берет на себя новости, погоду, постоянные напоминания в состоянии "
            "fired, профили Adult и Child в SQLite, двуязычный вебхук /v1/voice (RU/EN), многоязычное "
            "M3U8-радио с изоляцией детского профиля и опциональный Telegram-пульт рядом с MCP-сервером "
            "на 12 инструментов."
        ),
        "cta_gh": "Открыть на GitHub",
        "cta_install": "Сборка и запуск",
        "disclaimer": (
            "Проверено на рутованных Яндекс Станции Миди (cucumber) и Станции Лайт 2 (plum). Проект "
            "не связан с Яндексом и не поддерживается им. Предполагается, что root-доступ у вас уже "
            "есть; инструкций по рутованию и прошивок в репозитории нет."
        ),
        "nav_home": "Все проекты",
        "nav_ru": "RU",
        "nav_en": "English",
        "theme_dark": "Темная",
        "theme_light": "Светлая",
        "copy": "Копировать",
        "copied": "Скопировано",
        "sec_arch": "Четыре крейта, четкая граница",
        "cards": [
            (
                "station-hw",
                "Статический бинарник aarch64-musl без Tokio (~1,2 МБ). Управляет RGB-кольцом, 4-разрядными часами, ночником, рассветом и жестами датчика приближения с fail-closed авторизацией.",
            ),
            (
                "station-companion-mcp",
                "MCP-сервер на Streamable HTTP с 12 инструментами (10 для Child), двуязычным маршрутом /v1/voice (RU/EN) и профилями колонок Adult и Child в SQLite. Ведет многоязычный M3U8-каталог радио (radio_list, radio_now, изоляция детского профиля), ищет станции в Radio Browser для Adult, собирает фиды FeedKind::MtprotoRss с Bearer-авторизацией и очисткой текста под озвучку, ведет постоянные напоминания в состоянии fired, синхронные с жестом подтверждения station-hw, собирает новости из RSS/Atom, отдает погоду/AQI и утренний брифинг, плюс кнопки Telegram-пульта (подтверждение, отложить, смена профиля).",
            ),
            (
                "station-protocol",
                "Типизированные команды, правила приоритетного арбитража и TOML-профили железа (cucumber.toml, plum.toml).",
            ),
            (
                "station-telemetry",
                "Структурные JSON-логи, /healthz, /readyz и Prometheus-метрики /metrics для обоих демонов.",
            ),
        ],
        "sec_clock": "Цикл часов, погоды и воздуха на экране",
        "clock_p": (
            "Днем station-hw показывает 20 секунд штатные часы, затем 5 секунд температуру на улице и "
            "(если разница не меньше 2°C) 5 секунд «ощущается как» с мигающим значком градуса. Когда "
            "European AQI превышает заданный порог, добавляется 5-секундный кадр смога вида A 55 без "
            "значка градуса. Перед отрисовкой демон снимает текущую яркость и проверяет стабильность "
            "кадра за два тика, чтобы не затирать громкость и таймеры. В ночные тихие часы "
            "(23:00-07:00) на экране остаются спокойные статичные часы."
        ),
        "sec_hw": "Проверенные модели",
        "hw_headers": ["Модель", "Кодовое имя", "Индикация", "Датчики", "Статус"],
        "hw_rows": [
            ["Яндекс Станция Миди", "cucumber", "Кольцо 24 LED, логотип 6 LED, часы 4 разряда (aw21036)", "Освещенность LTR-308, приближение AW96105", "Проверено в быту"],
            ["Яндекс Станция Лайт 2", "plum", "Кольцо 12 LED, 36-сегментные часы", "Датчик освещенности", "Проверено в быту"],
        ],
        "sec_install": "Сборка и проверка",
        "install_cmd": (
            "cargo test --workspace --locked\n"
            "cargo test -p station-companion-mcp --no-default-features --locked\n\n"
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \\\n"
            "  cargo build --release --locked --target aarch64-unknown-linux-musl -p station-hw"
        ),
        "sec_faq": "Частые вопросы",
        "faqs": [
            (
                "Есть ли в репозитории инструкции по рутованию или прошивки?",
                "Нет. Проект рассчитан на устройства, где у вас уже есть root-доступ, и не содержит файлов производителя.",
            ),
            (
                "Можно ли запускать station-companion-mcp без Telegram?",
                "Да. Пульт вынесен за опциональную Cargo-фичу telegram (teloxide 0.17.0 и tg-raw v0.4.0) и не запускается, пока не задан TELEGRAM_BOT_TOKEN. Фича добавляет пейджер и цветные инлайн-кнопки для напоминаний и профилей колонок.",
            ),
            (
                "Как защищен доступ по локальной сети или VPN?",
                "Оба демона по умолчанию слушают 127.0.0.1 и отказываются стартовать на внешних адресах без Bearer-токенов. Текст из RSS и Telegram оборачивается в маркеры с одноразовым nonce до передачи в LLM.",
            ),
        ],
        "footer_author": "Александр Гончаров (websanya)",
        "footer_related": "Связанный проект: station-panel",
        "footer_license": "MIT OR Apache-2.0",
        "feature_list": [
            "Статический Rust-демон aarch64-musl без Tokio для железа колонки",
            "Цикл 20/5/5 для часов, температуры, ощущается как и индекса качества воздуха AQI",
            "MCP-сервер с 12 инструментами (10 для Child), профилями Adult и Child и двуязычными маршрутами /v1/voice и /v1/voice/{station}",
            "Многоязычный M3U8-каталог радио с radio_list, radio_now и изоляцией детского профиля",
            "Фиды MtprotoRss с Bearer-авторизацией и очисткой текста под озвучку",
            "Постоянные напоминания в состоянии fired, синхронные с жестом подтверждения station-hw",
            "Опциональные кнопки Telegram-пульта (подтверждение, отложить, смена профиля) за Cargo-фичей",
            "Fail-closed Bearer-авторизация и Prometheus /metrics",
        ],
        "breadcrumb_home": "websanya Open Source",
    },
}


def build_json_ld(lang: str) -> str:
    c = CONTENT[lang]
    is_ru = lang == "ru"
    person_name = "Александр Гончаров" if is_ru else "Alexander Goncharov"
    alt_names = (
        ["websanya", "Alexander Goncharov", "Вебсаня"]
        if is_ru
        else ["websanya", "Александр Гончаров", "Вебсаня"]
    )
    graph = {
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "Person",
                "@id": PERSON_ID,
                "name": person_name,
                "alternateName": alt_names,
                "url": "https://websanya.ru/",
                "sameAs": PERSON_SAME_AS,
            },
            {
                "@type": "WebPage",
                "@id": f"{c['url']}#webpage",
                "url": c["url"],
                "name": c["title"],
                "description": c["description"],
                "inLanguage": lang,
                "isPartOf": {"@id": f"{ORIGIN}/#website"},
                "mainEntity": {"@id": f"{BASE_URL}#software"},
                "primaryImageOfPage": {"@type": "ImageObject", "url": c["og_image"]},
                "relatedLink": [RELATED_RU if is_ru else RELATED_EN, "https://websanya.ru/"],
                "datePublished": PUBLISHED_DATE,
                "dateModified": RELEASE_DATE,
            },
            {
                "@type": "BreadcrumbList",
                "@id": f"{c['url']}#breadcrumb",
                "itemListElement": [
                    {
                        "@type": "ListItem",
                        "position": 1,
                        "name": c["breadcrumb_home"],
                        "item": f"{ORIGIN}/ru/" if is_ru else f"{ORIGIN}/",
                    },
                    {
                        "@type": "ListItem",
                        "position": 2,
                        "name": REPO,
                        "item": c["url"],
                    },
                ],
            },
            {
                "@type": ["SoftwareApplication", "SoftwareSourceCode"],
                "@id": f"{BASE_URL}#software",
                "name": REPO,
                "description": c["description"],
                "url": c["url"],
                "codeRepository": GH_URL,
                "programmingLanguage": "Rust",
                "operatingSystem": "Linux (aarch64-musl, x86_64)",
                "applicationCategory": "UtilitiesApplication",
                "softwareVersion": VERSION,
                "datePublished": PUBLISHED_DATE,
                "dateModified": RELEASE_DATE,
                "license": "https://opensource.org/licenses/MIT",
                "downloadUrl": f"{GH_URL}/releases",
                "installUrl": f"{c['url']}#install",
                "softwareRequirements": "Rooted Linux smart speaker (aarch64) and Rust 1.94+ or prebuilt binaries",
                "softwareHelp": f"{GH_URL}/blob/main/README.md",
                "featureList": c["feature_list"],
                "author": {"@id": PERSON_ID},
                "offers": {"@type": "Offer", "price": "0", "priceCurrency": "USD"},
            },
        ],
    }
    raw = json.dumps(graph, ensure_ascii=False, separators=(",", ":"))
    return raw.replace("</", "<\\/")


def render_html(lang: str) -> str:
    c = CONTENT[lang]
    is_ru = lang == "ru"
    base = "../" if is_ru else ""
    t = nbsp_ru if is_ru else (lambda s: s)

    cards_html = "\n".join(
        f'        <article class="card">\n'
        f'          <h3><code>{html.escape(name)}</code></h3>\n'
        f'          <p>{html.escape(t(desc))}</p>\n'
        f"        </article>"
        for name, desc in c["cards"]
    )
    headers_html = "".join(f'<th scope="col">{html.escape(h)}</th>' for h in c["hw_headers"])
    rows_html = "\n".join(
        "          <tr>"
        + f'<th scope="row">{html.escape(row[0])}</th>'
        + "".join(f"<td>{html.escape(cell)}</td>" for cell in row[1:])
        + "</tr>"
        for row in c["hw_rows"]
    )
    faqs_html = "\n".join(
        f"        <details>\n"
        f"          <summary>{html.escape(t(q))}</summary>\n"
        f"          <p>{html.escape(t(a))}</p>\n"
        f"        </details>"
        for q, a in c["faqs"]
    )

    en_link = (
        f'<a class="pill" href="../" hreflang="en" lang="en">{html.escape(c["nav_en"])}</a>'
        if is_ru
        else f'<a class="pill" href="./" hreflang="en" lang="en" aria-current="page">{html.escape(c["nav_en"])}</a>'
    )
    ru_link = (
        f'<a class="pill" href="./" hreflang="ru" lang="ru" aria-current="page">{html.escape(c["nav_ru"])}</a>'
        if is_ru
        else f'<a class="pill" href="ru/" hreflang="ru" lang="ru">{html.escape(c["nav_ru"])}</a>'
    )
    hub_href = f"{ORIGIN}/ru/" if is_ru else f"{ORIGIN}/"
    related_href = RELATED_RU if is_ru else RELATED_EN
    html_attr = ' data-asset-base="../"' if is_ru else ""

    return f"""<!DOCTYPE html>
<html lang="{lang}"{html_attr}>
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta http-equiv="Content-Security-Policy" content="{CSP}">
  <meta name="color-scheme" content="light dark">
  <meta id="meta-theme-color" name="theme-color" content="#0d1016">
  <script src="{base}theme-init.js"></script>
  <title>{html.escape(c["title"])}</title>
  <meta name="description" content="{html.escape(c["description"])}">
  <link rel="canonical" href="{c["url"]}">
  <link rel="alternate" hreflang="en" href="{BASE_URL}">
  <link rel="alternate" hreflang="ru" href="{RU_URL}">
  <link rel="alternate" hreflang="x-default" href="{BASE_URL}">
  <link rel="alternate" type="text/markdown" href="{c["md_url"]}">
  <link rel="me" href="https://websanya.ru/">
  <link rel="icon" href="{base}favicon.ico" sizes="32x32">
  <link rel="icon" type="image/png" sizes="48x48" href="{base}favicon-48x48.png">
  <link rel="icon" type="image/svg+xml" href="{base}favicon.svg" sizes="any">
  <link rel="apple-touch-icon" sizes="180x180" href="{base}apple-touch-icon.png">
  <link rel="manifest" href="{base}site.webmanifest">
  <meta property="og:type" content="website">
  <meta property="og:site_name" content="websanya Open Source">
  <meta property="og:locale" content="{c["locale"]}">
  <meta property="og:locale:alternate" content="{c["alt_locale"]}">
  <meta property="og:title" content="{html.escape(c["title"])}">
  <meta property="og:description" content="{html.escape(c["description"])}">
  <meta property="og:url" content="{c["url"]}">
  <meta property="og:image" content="{c["og_image"]}">
  <meta property="og:image:type" content="image/png">
  <meta property="og:image:width" content="1200">
  <meta property="og:image:height" content="630">
  <meta property="og:image:alt" content="{html.escape(c["og_alt"])}">
  <meta name="twitter:card" content="summary_large_image">
  <meta name="twitter:title" content="{html.escape(c["title"])}">
  <meta name="twitter:description" content="{html.escape(c["description"])}">
  <meta name="twitter:image" content="{c["og_image"]}">
  <meta name="twitter:image:alt" content="{html.escape(c["og_alt"])}">
  <link rel="stylesheet" href="{base}styles.css">
  <script type="application/ld+json">{build_json_ld(lang)}</script>
</head>
<body>
  <div class="wrap">
    <header class="topbar">
      <a class="brand" href="{c["url"]}">
        <img src="{base}favicon.svg" alt="" width="24" height="24">
        <span>{REPO}</span>
      </a>
      <nav class="nav-controls" aria-label="Navigation">
        <a class="pill" href="{hub_href}">{html.escape(c["nav_home"])}</a>
        {en_link}
        {ru_link}
        <button id="theme-toggle" class="pill" type="button" data-label-dark="{html.escape(c["theme_dark"])}" data-label-light="{html.escape(c["theme_light"])}">{html.escape(c["theme_dark"])}</button>
      </nav>
    </header>

    <main>
      <div class="hero">
        <span class="eyebrow">{html.escape(c["eyebrow"])}</span>
        <h1>{html.escape(t(c["h1"]))}</h1>
        <p class="lead">{html.escape(t(c["lead"]))}</p>
        <div class="cta-row">
          <a class="btn primary" href="{GH_URL}">{html.escape(c["cta_gh"])}</a>
          <a class="btn" href="#install">{html.escape(c["cta_install"])}</a>
        </div>
        <p class="disclaimer">{html.escape(t(c["disclaimer"]))}</p>
      </div>

      <section aria-labelledby="sec-arch">
        <h2 id="sec-arch">{html.escape(c["sec_arch"])}</h2>
        <div class="grid">
{cards_html}
        </div>
      </section>

      <section aria-labelledby="sec-clock">
        <h2 id="sec-clock">{html.escape(c["sec_clock"])}</h2>
        <p>{html.escape(t(c["clock_p"]))}</p>
      </section>

      <section aria-labelledby="sec-hw">
        <h2 id="sec-hw">{html.escape(c["sec_hw"])}</h2>
        <table>
          <thead>
            <tr>{headers_html}</tr>
          </thead>
          <tbody>
{rows_html}
          </tbody>
        </table>
      </section>

      <section id="install" aria-labelledby="sec-install">
        <h2 id="sec-install">{html.escape(c["sec_install"])}</h2>
        <div class="code-block">
          <button class="copy-btn" type="button" data-copy="{html.escape(c["copy"])}" data-copied="{html.escape(c["copied"])}">{html.escape(c["copy"])}</button>
          <pre><code>{html.escape(c["install_cmd"])}</code></pre>
        </div>
      </section>

      <section class="faq" aria-labelledby="sec-faq">
        <h2 id="sec-faq">{html.escape(c["sec_faq"])}</h2>
{faqs_html}
      </section>
    </main>

    <footer>
      <span><a href="https://websanya.ru/">{html.escape(c["footer_author"])}</a> · {html.escape(c["footer_license"])}</span>
      <span><a href="{related_href}">{html.escape(c["footer_related"])}</a> · <a href="{BASE_URL}llms.txt">llms.txt</a></span>
    </footer>
  </div>
  <script src="{base}app.js" defer></script>
</body>
</html>
"""


def render_404() -> str:
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex">
  <meta http-equiv="Content-Security-Policy" content="{CSP}">
  <meta name="color-scheme" content="light dark">
  <meta id="meta-theme-color" name="theme-color" content="#0d1016">
  <script src="/{REPO}/theme-init.js"></script>
  <title>404 | {REPO}</title>
  <link rel="stylesheet" href="/{REPO}/styles.css">
</head>
<body>
  <div class="wrap">
    <main class="hero">
      <h1>404</h1>
      <p class="lead">Page not found.</p>
      <div class="cta-row">
        <a class="btn primary" href="/{REPO}/">English home</a>
        <a class="btn" href="/{REPO}/ru/">Русская версия</a>
      </div>
    </main>
  </div>
</body>
</html>
"""


def render_sitemap() -> str:
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"
        xmlns:xhtml="http://www.w3.org/1999/xhtml">
  <url>
    <loc>{BASE_URL}</loc>
    <lastmod>{RELEASE_DATE}</lastmod>
    <xhtml:link rel="alternate" hreflang="en" href="{BASE_URL}"/>
    <xhtml:link rel="alternate" hreflang="ru" href="{RU_URL}"/>
    <xhtml:link rel="alternate" hreflang="x-default" href="{BASE_URL}"/>
  </url>
  <url>
    <loc>{RU_URL}</loc>
    <lastmod>{RELEASE_DATE}</lastmod>
    <xhtml:link rel="alternate" hreflang="en" href="{BASE_URL}"/>
    <xhtml:link rel="alternate" hreflang="ru" href="{RU_URL}"/>
    <xhtml:link rel="alternate" hreflang="x-default" href="{BASE_URL}"/>
  </url>
</urlset>
"""


def render_llms() -> str:
    return f"""# {REPO}

> Open-source Rust hardware daemon (aarch64-musl) and 12-tool Streamable HTTP MCP companion server by Alexander Goncharov (websanya) for rooted Linux smart speakers, verified on Yandex Station Midi (cucumber) and Station Lite 2 (plum). Runs offline-safe 7-segment clock weather cycles, Adult/Child speaker profiles, bilingual RU/EN /v1/voice webhook routes, a multilingual M3U8 radio engine with radio_list and radio_now, Child radio isolation, MtprotoRss feeds, persistent fired reminders, and an optional Telegram remote on teloxide 0.17.0 and tg-raw v0.4.0.

### Disambiguation and scope
- Not affiliated with or endorsed by Yandex; codenames cucumber and plum refer to rooted Linux smart speaker hardware.
- Assumes root shell access already exists on the speaker; ships no rooting guides, firmware dumps, or vendor audio files.
- Built with Rust 1.94+. Covers Adult/Child speaker profiles, RU/EN /v1/voice webhook routes, M3U8 radio, MtprotoRss feeds, and persistent fired reminders.
- Local catalog stations take priority over the built-in assistant FM radio by design.
- Optional Telegram remote on teloxide 0.17.0 and tg-raw v0.4.0 behind the telegram Cargo feature.
- Third-party tools (bt-proxy, shairport-sync, nqptp) are not bundled.
- Release version `{VERSION}`, last updated `{RELEASE_DATE}`.

## Project pages
- [station-suite landing (EN)]({BASE_URL}): Overview, hardware matrix, build commands, and FAQ
- [station-suite landing (RU)]({RU_URL}): Russian landing page with full feature overview
- [Markdown mirror (EN)]({BASE_URL}index.md): Plain Markdown mirror of the English page
- [Markdown mirror (RU)]({RU_URL}index.md): Plain Markdown mirror of the Russian page

## Source and releases
- [GitHub repository]({GH_URL}): Rust workspace (station-protocol, station-telemetry, station-hw, station-companion-mcp)
- [Releases and SBOM]({GH_URL}/releases): Prebuilt aarch64-musl and x86_64 binaries with CycloneDX SBOM and SLSA provenance
- [Security policy]({GH_URL}/blob/main/SECURITY.md): Threat model, fail-closed auth defaults, and vulnerability reporting

## Related projects
- [station-panel]({RELATED_EN}): Vue 3 and Legato UI web control panel for rooted Yandex Station speakers (separate repository)
- [station-panel llms.txt]({RELATED_EN}llms.txt): Facts and scope for station-panel
- [tonearm]({ORIGIN}/tonearm/): Headless Rust Apple Music daemon with /live.mp3 and /live.flac streams (sink PCM), REST/SSE, and MCP
- [tonearm llms.txt]({ORIGIN}/tonearm/llms.txt): Facts and scope for tonearm
- [tg-mtproto-rss]({ORIGIN}/tg-mtproto-rss/): Standalone passive Rust MTProto Telegram-to-RSS bridge (separate repository)
- [tg-mtproto-rss llms.txt]({ORIGIN}/tg-mtproto-rss/llms.txt): Facts and scope for tg-mtproto-rss
- [websanya Open Source Hub]({ORIGIN}/): Catalog of open-source projects by Alexander Goncharov
- [Author llms.txt](https://websanya.ru/llms.txt): Canonical author profile
"""


def render_md(lang: str) -> str:
    c = CONTENT[lang]
    lines = [
        f"# {REPO}",
        "",
        c["lead"],
        "",
        c["disclaimer"],
        "",
        f"## {c['sec_arch']}",
        "",
    ]
    for name, desc in c["cards"]:
        lines.append(f"- `{name}`. {desc}")
    lines += [
        "",
        f"## {c['sec_clock']}",
        "",
        c["clock_p"],
        "",
        f"## {c['sec_install']}",
        "",
        "```bash",
        c["install_cmd"],
        "```",
        "",
        f"## {c['sec_faq']}",
        "",
    ]
    for q, a in c["faqs"]:
        lines.append(f"### {q}")
        lines.append("")
        lines.append(a)
        lines.append("")
    lines.append(f"Source: {GH_URL}")
    lines.append("")
    return "\n".join(lines)


def render_manifest() -> str:
    data = {
        "name": REPO,
        "short_name": REPO,
        "start_url": BASE_URL,
        "display": "standalone",
        "background_color": "#0d1016",
        "theme_color": "#0d1016",
        "icons": [
            {"src": "icon-192.png", "sizes": "192x192", "type": "image/png"},
            {"src": "icon-512.png", "sizes": "512x512", "type": "image/png"},
        ],
    }
    return json.dumps(data, indent=2) + "\n"


def check_changelog() -> None:
    text = CHANGELOG.read_text(encoding="utf-8")
    expected = f"## [{VERSION}] - {RELEASE_DATE}"
    if expected not in text:
        raise SystemExit(f"CHANGELOG.md missing expected header: {expected}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="Fail if generated files differ")
    args = parser.parse_args()

    check_changelog()

    outputs = {
        SITE / "index.html": render_html("en"),
        SITE / "ru" / "index.html": render_html("ru"),
        SITE / "404.html": render_404(),
        SITE / "sitemap.xml": render_sitemap(),
        SITE / "llms.txt": render_llms(),
        SITE / "index.md": render_md("en"),
        SITE / "ru" / "index.md": render_md("ru"),
        SITE / "site.webmanifest": render_manifest(),
    }

    mismatches = []
    for path, content in outputs.items():
        if "\u202f" in content:
            raise SystemExit(f"Forbidden U+202F found in {path}")
        if args.check:
            if not path.exists() or path.read_text(encoding="utf-8") != content:
                mismatches.append(str(path.relative_to(ROOT)))
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")

    if mismatches:
        print("Out-of-date generated files:", ", ".join(mismatches), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
