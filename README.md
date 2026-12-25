# station-suite

[English](README.en.md) | [Страница проекта](https://websanya.github.io/station-suite/ru/)

Набор демонов и библиотек на Rust для рутованных умных колонок на Linux. Проект разделяет управление железом на самой колонке и тяжелый серверный контур (новости, погода, напоминания, радио, опциональный Telegram-пейджер и пульт) по Streamable HTTP MCP, с отдельным быстрым HTTP-маршрутом для голоса.

Проверено в живой эксплуатации на рутованных Яндекс Станции Миди (`cucumber`) и Станции Лайт 2 (`plum`). Проект не связан с Яндексом и не поддерживается им (торговые марки принадлежат их правообладателям). Предполагается, что root-доступ на устройстве у вас уже есть. Инструкций по рутованию, прошивок, системных звуков и извлеченных с колонки файлов в репозитории нет и не будет.

## Состав workspace

В репозитории собраны четыре крейта:

- `station-protocol` описывает команды, приоритеты арбитража и TOML-профили железа (`profiles/cucumber.toml`, `profiles/plum.toml`).
- `station-telemetry` добавляет структурные JSON-логи, `/healthz`, `/readyz` и Prometheus-метрики `/metrics`.
- `station-hw` работает прямо на колонке как статический бинарник `aarch64-unknown-linux-musl` без Tokio (~1,2 МБ). Управляет кольцом, логотипом, ночником, рассветом, датчиком приближения и 7-сегментными часами.
- `station-companion-mcp` крутится на домашнем сервере или VPS и отдает 10 MCP-инструментов для голосовой модели.

## Что умеет связка

На экране колонки цикл по умолчанию показывает 20 секунд штатные часы, затем 5 секунд реальную температуру за окном, затем (если разница не меньше 2°C) 5 секунд температуру «ощущается как» с мигающим значком градуса. При повышенном загрязнении воздуха (European AQI от заданного порога) добавляется 5-секундный кадр вида `A 55`. Перед показом `station-hw` снимает снимок яркости и сегментов, проверяет стабильность кадра и пропускает восстановление, если за эти 5 секунд экран перехватил штатный интерфейс (громкость, таймер, анимация). Ночью в заданном окне (например, `23:00-07:00`) экран остается спокойными часами.

Серверный `station-companion-mcp` берет на себя 10 инструментов:

- `news_digest` собирает RSS/Atom-ленты и каналы через RSS-Bridge, вырезает рекламные маркеры, схлопывает дубли по коэффициенту Жаккара и оборачивает текст в маркеры недоверенных данных с одноразовым nonce.
- `reminder_create`, `reminder_list`, `reminder_ack` ведут многоступенчатые напоминания в SQLite (например, накануне вечером и за час до события).
- `radio_search` ищет потоки через Radio Browser.
- `weather_details` и `morning_briefing` забирают погоду, давление в мм рт. ст., осадки на 12 часов и European AQI через Open-Meteo, а брифинг склеивает погоду, ближайшие напоминания и свежие заголовки.
- `station_control` пробрасывает команды на `station-hw` (для нескольких колонок задайте `[station_hw_urls]`, подключите каждую колонку к `/mcp/<alias>` и при необходимости передавайте `station` или `"all"`; вспышки напоминаний и пейджера рассылаются на все доступные колонки).
- `pager_inbox` и `pager_send` реализуют двусторонний Telegram-пейджер с белым списком `chat_id` и отдельным SOCKS5-прокси. Пейджер вынесен за Cargo-фичу `telegram` (включена по умолчанию) и запускается только при наличии `TELEGRAM_BOT_TOKEN`.

Помимо MCP-инструментов:

- Профили `Adult` и `Child` хранятся в SQLite.
- Быстрые голосовые маршруты `/v1/voice` и `/v1/voice/{station}` принимают запросы отдельно от MCP; второй адресует конкретную колонку по алиасу.
- Тип источника `FeedKind::MtprotoRss` читает ленты [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/ru/) с Bearer-авторизацией и очищает новости для озвучивания голосом.
- Сработавшие напоминания удерживаются в состоянии `fired`, а жест подтверждения на `station-hw` синхронизируется с сервером.
- Telegram-пульт на `teloxide` 0.17.0 и `tg-raw` v0.4.0 показывает цветные inline-кнопки: подтвердить напоминание (ack), отложить его (snooze) и переключить профиль (profile).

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

## Лицензия

Двойная лицензия [MIT](LICENSE-MIT) или Apache-2.0 на ваш выбор.
