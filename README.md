# station-suite

[English](README.en.md) | [Страница проекта](https://websanya.github.io/station-suite/ru/)

[![CI](https://github.com/websanya/station-suite/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/websanya/station-suite/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/websanya/station-suite)](https://github.com/websanya/station-suite/releases/latest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-green)](#лицензия)

Набор демонов и библиотек на Rust для рутованных умных колонок на Linux. Проект разделяет управление железом на самой колонке и тяжелый серверный контур (новости, погода, напоминания, радио, опциональный Telegram-пейджер и пульт) по Streamable HTTP MCP, с отдельным быстрым HTTP-маршрутом для голоса.

Проверено в живой эксплуатации на рутованных Яндекс Станции Миди (`cucumber`) и Станции Лайт 2 (`plum`). Проект не связан с Яндексом и не поддерживается им (торговые марки принадлежат их правообладателям). Предполагается, что root-доступ на устройстве у вас уже есть. Инструкций по рутованию, прошивок, системных звуков и извлеченных с колонки файлов в репозитории нет и не будет.

## Состав workspace

В репозитории собраны четыре крейта:

- `station-protocol` описывает команды, приоритеты арбитража и TOML-профили железа (`profiles/cucumber.toml`, `profiles/plum.toml`).
- `station-telemetry` добавляет структурные JSON-логи, `/healthz`, `/readyz` и Prometheus-метрики `/metrics`.
- `station-hw` работает прямо на колонке как статический бинарник `aarch64-unknown-linux-musl` без Tokio (~1,2 МБ). Управляет кольцом, логотипом, ночником, рассветом, датчиком приближения и 7-сегментными часами.
- `station-companion-mcp` крутится на домашнем сервере или VPS и отдает 12 MCP-инструментов (детскому профилю 10) для голосовой модели.

## Что умеет связка

На экране колонки цикл по умолчанию показывает 20 секунд штатные часы, затем 5 секунд реальную температуру за окном, затем (если разница не меньше 2°C) 5 секунд температуру «ощущается как» с мигающим значком градуса. При повышенном загрязнении воздуха (European AQI от заданного порога) добавляется 5-секундный кадр вида `A 55`. Перед показом `station-hw` снимает снимок яркости и сегментов, проверяет стабильность кадра и пропускает восстановление, если за эти 5 секунд экран перехватил штатный интерфейс (громкость, таймер, анимация). Ночью в заданном окне (например, `23:00-07:00`) экран остается спокойными часами.

Серверный `station-companion-mcp` берет на себя 12 инструментов (в профиле `Child` их 10):

- `news_digest` собирает RSS/Atom-ленты и каналы через RSS-Bridge, вырезает рекламные маркеры, схлопывает дубли по коэффициенту Жаккара и оборачивает текст в маркеры недоверенных данных с одноразовым nonce.
- `reminder_create`, `reminder_list`, `reminder_ack` ведут многоступенчатые напоминания в SQLite (например, накануне вечером и за час до события).
- `radio_search` сначала ищет в локальном каталоге, затем через Radio Browser (отфильтровывая непубличные IP), отдает `stream_id` вида `companion:radio:<id>` и оборачивает метаданные в маркеры с одноразовым nonce.
- `radio_list` показывает станции каталога (параметр `group` необязателен).
- `radio_now` сообщает о последней запущенной станции (`updated_at`) и при `icy: true` запрашивает название трека из ICY (до 200 символов, в маркерах с одноразовым nonce).
- `weather_details` и `morning_briefing` забирают погоду, давление в мм рт. ст., осадки на 12 часов и European AQI через Open-Meteo, а брифинг склеивает погоду, ближайшие напоминания и свежие заголовки.
- `station_control` пробрасывает команды на `station-hw` (для нескольких колонок задайте `[station_hw_urls]`, подключите каждую колонку к `/mcp/<alias>` и при необходимости передавайте `station` или `"all"`; вспышки напоминаний и пейджера рассылаются на все доступные колонки).
- `pager_inbox` и `pager_send` реализуют двусторонний Telegram-пейджер с белым списком `chat_id` и отдельным SOCKS5-прокси. Пейджер вынесен за Cargo-фичу `telegram` (включена по умолчанию) и запускается только при наличии `TELEGRAM_BOT_TOKEN`.

Помимо MCP-инструментов:

- Профили `Adult` и `Child` хранятся в SQLite.
- Быстрые голосовые маршруты `/v1/voice` и `/v1/voice/{station}` принимают запросы на русском и английском отдельно от MCP. Второй адресует конкретную колонку по алиасу.
- Тип источника `FeedKind::MtprotoRss` читает ленты [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/ru/) с Bearer-авторизацией и очищает новости для озвучивания голосом.
- Сработавшие напоминания удерживаются в состоянии `fired`, а жест подтверждения на `station-hw` синхронизируется с сервером.
- Telegram-пульт на `teloxide` 0.17.0 и `tg-raw` v0.4.0 показывает цветные inline-кнопки: подтвердить напоминание (ack), отложить его (snooze) и переключить профиль (profile).

## Радио

Каталог настраивается в секции `[radio]` (`dir`, `search`, `country`, `mirrors`). Язык по умолчанию задает необязательный параметр `default_language` (`en` или `ru`). Из каталога `dir` читаются файлы M3U и M3U8, изменения подхватываются примерно за 20 секунд.

Загрузчик понимает UTF-8 BOM, CRLF, запятые в кавычках внутри `#EXTINF`, алиасы на разных языках, `tvg-name`, алиасы групп и встроенные двуязычные синонимы жанров. Повторный `tvg-id` добавляет запасной URL. При дубле алиаса побеждает первый файл (с предупреждением). HLS-плейлисты отклоняются. Пример с публичными станциями лежит в `config/radio/public-radio.example.m3u8`.

```bash
station-companion-mcp --config companion.toml --radio-check
station-companion-mcp --config companion.toml --radio-import "jazz"
```

Импорт принимает `--group`, `--file`, `--aliases` и `--child-safe`. Обе команды работают до проверки `COMPANION_MCP_TOKEN`.

Голосом можно:

- включить группу и переключаться фразой «следующая станция» или "next station" (пока радио активно, также «дальше» и "next")
- вернуться к последней станции фразой «включи радио» или "play radio"
- спросить «какая это станция» или "what station is this" (пока радио активно, также «что сейчас играет» и "what is playing")
- искать фразами «найди радио», "find radio" или «включи радио 101» (сначала каталог, потом Radio Browser)

Короткие «включи <X>» и "play <X>" считаются радио только если есть слово «радио» или FM и одновременно найдена станция или группа в каталоге, чтобы не перехватывать названия песен. Одиночные «стоп», «пауза», "stop" и "pause" остаются штатной прошивке.

Станции из локального каталога по замыслу имеют приоритет над встроенным FM-радио ассистента.

Профиль `Child` в `/v1/voice/{station}` и радиоинструментах MCP видит только станции с `child-safe="true"`. При объединении дублирующегося `tvg-id` флаг работает по принципу fail-closed. По умолчанию флаг выключен, Radio Browser для детей отключен, а при ошибке SQLite действует профиль `Child`.

Перед запуском каждый поток проверяется (1,2 с на URL, не больше 3 с всего). Адреса проверяются после DNS-резолва при серверном preflight и ICY-запросах. Потокам без `rb-uuid` из вашего каталога разрешены LAN и WireGuard, а записям с `rb-uuid` (если не задан `allow-lan="true"`), Radio Browser и внешним редиректам только публичные IP.

В секции `[radio]` параметр `relay` (по умолчанию `true`) включает встроенный HTTP-прокси, а необязательный `stream_base_url` задает его адрес для колонки. Если `listen` смотрит на loopback или wildcard (`0.0.0.0`), релей включается только при заданном `stream_base_url`. Маршрут `GET/HEAD /v1/radio/stream/{ticket}` удаляет метаданные `icy-metaint` для совместимости с GStreamer на колонке, при этом `radio_sessions.stream_url` хранит исходный URL для `radio_now`.

В голосовых командах наряду с повелительной формой работают инфинитивы («включить», «выключить», «показать»).

## Ограничения и границы

- Профили железа проверены на `cucumber` (включая обход залипания `aw21036` на `sync:clock-0/1`) и `plum`. Другие платы с Linux sysfs LED заработают после добавления своего TOML-профиля, но на них я код не гонял.
- `station-hw` и `station-companion-mcp` по умолчанию слушают `127.0.0.1` и падают при старте на не-loopback адресе без токена (`STATION_HW_TOKEN` / `COMPANION_MCP_TOKEN`).
- Сторонние компоненты вроде `bt-proxy`, `shairport-sync` и `nqptp` в релизы не включаются (ставятся отдельно из их апстримов).

## Сборка и запуск

```bash
cargo test --workspace --locked
cargo test -p station-companion-mcp --no-default-features --locked

CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --locked --target aarch64-unknown-linux-musl -p station-hw
```

Скопируйте `config/companion.example.toml` в `/etc/station-companion/companion.toml`, передайте секреты через `EnvironmentFile` или `LoadCredential=` и установите юниты из `deploy/`. Схема метрик и эндпоинтов описана в `observability/README.md`.

## Проверка релизов

К каждому релизу прикладываются `SHA256SUMS`, CycloneDX SBOM (`station-suite.cdx.json`) и SLSA-аттестация сборки:

```bash
gh attestation verify station-hw-aarch64-unknown-linux-musl --repo websanya/station-suite
```

## Другие проекты автора

- [tonearm](https://websanya.github.io/tonearm/ru/): headless-демон Apple Music на Rust (HTTP/MP3, REST/SSE, MCP, быстрый voice-webhook для `quasar-bridge`)
- [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/ru/): пассивный Rust MTProto-мост из закрытых Telegram-каналов в RSS 2.0 с SOCKS5
- [Все проекты websanya](https://websanya.github.io/ru/)

---

На [Boosty](https://boosty.to/websanya) можно поддержать тестирование на других моделях колонок.

## Лицензия

Двойная лицензия [MIT](LICENSE-MIT) или Apache-2.0 на ваш выбор.
