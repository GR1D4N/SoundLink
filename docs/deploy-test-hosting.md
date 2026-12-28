# Тестовый деплой сервера SoundLink (бесплатно)

Практический гайд, как поднять `Server/` в интернете для тестов клиентов.
Продовая конфигурация (Caddy + Let's Encrypt) — в `Server/README.md` §7; здесь —
бесплатные варианты «за 15 минут» и ограничения каждого.

## Почему сервер нельзя положить на serverless (Vercel, Cloudflare Workers и т.п.)

SoundLink-сервер — **долгоживущий однопроцессный демон**, и это зафиксировано
в архитектуре (`docs/architecture.md`: single-node, состояние комнат в памяти):

| Потребность сервера | Serverless (Vercel Functions/Hobby) |
|---|---|
| WebSocket без ограничения времени | ✕ жёсткий лимит длительности функции: 300 с на Hobby (соединение рвётся каждые 5 мин; комнаты живут тиками 1 с и хабами в памяти) |
| Общий WS-hub для всех слушателей комнаты | ✕ нет affinity между инстансами, broadcast видят только «свои» сокеты — потребуется Redis-шина (переписывающая P1-слой hub'ов) |
| `data/rooms/*.json`, загрузки, `secret.key` | ✕ нет постоянной ФС (только `/tmp`, обнуляется) |
| yt-dlp как subprocess | ✕ exec внешних бинарей недоступен |
| HTTP Range-прокси длинных медиа-потоков | ✕ лимит длительности запроса |

Сам Vercel в документации по WebSocket рекомендует выносить такие workload'ы на
контейнер/VM. Для тестов подходят платформы ниже.

## Вариант A. Быстрый туннель с локальной машины (0 регистраций, ~2 минуты)

Если нужно просто подключить клиента извне к локальному серверу — проброс вместо
хостинга. Сервер остаётся у вас (диск, yt-dlp, TLS-офф):

```bash
# терминал 1 — сервер (dev-режим)
cd Server && Scripts/run.sh            # http://127.0.0.1:8090

# терминал 2 — облачный туннель с бесплатным https-доменом
brew install cloudflared                # или скачать с developers.cloudflare.com
cloudflared tunnel --url http://127.0.0.1:8090
# → выдаст https://<случайное>.trycloudflare.com
```

В клиенте адрес комнаты: `https://<случайное>.trycloudflare.com` (TLS терминируется
на стороне Cloudflare, WS и Range проходят). Ограничения: URL меняется при рестарте
туннеля; рейт-лимитеры видят IP прокси Cloudflare (на тесты не влияет, но при
желании добавьте диапазоны CF в `SL_TRUSTED_PROXIES`); хостинг «пока горит терминал».
Этот вариант идеален для первого кросс-теста «Mac ↔ сервер в интернете».

## Вариант B. Fly.io (рекомендуемый хостинг для тестов)

Формат «$5/мес бесплатного трафика-использования» (нужна карта; без неё машина
глушится через 5 минут). Docker-образ сервера готов; TLS даёт сам Fly на
`https://<имя>.fly.dev` — домен и сертификаты не нужны вовсе.

```bash
brew install flyctl                     # или curl -L https://fly.io/install.sh | sh
fly auth login                          # или fly auth signup
cd Server
```

`fly.toml` (положить рядом с Dockerfile):

```toml
app = "soundlink-test"                  # уникальное имя
primary_region = "fra"

[build]

[mounts]
  source = "soundlink_data"
  destination = "/data"                 # комнаты, загрузки, secret.key

[[services]]
  internal_port = 8090
  protocol = "tcp"
  auto_start_machines = true
  auto_stop_machines = "stop"           # важно: иначе машина крутится 24/7
  min_machines_running = 0
  processes = ["app"]
  [services.concurrency]
    type = "connections"
    hard_limit = 250
    soft_limit = 200
  [[services.ports]]
    port = 80
    handlers = ["http"]
    force_https = true
  [[services.ports]]
    port = 443
    handlers = ["tls", "http"]
  [[services.tcp_checks]]
    interval = "30s"
    timeout = "5s"
    grace_period = "20s"

[env]
  SL_ADDR = ":8090"
  SL_DATA_DIR = "/data"
  SL_TLS_MODE = "off"                   # TLS терминирует Fly
  SL_MAX_ROOMS = "100"
  SL_MAX_UPLOAD_MB = "25"
  SL_MAX_ROOM_MEDIA_MB = "128"
```

```bash
fly volumes create soundlink_data --size 1 --region fra
fly launch --no-deploy                # проверит generated config, не перетирайте свой fly.toml
fly deploy
fly open /healthz                     # ok:true
fly certs add <свой домен, опционально> # или просто https://soundlink-test.fly.dev
```

Особенности и подводные камни:
- **TLS выключен на приложении** — это корректно: Fly ставит сертификат на
  `*.fly.dev` сам. `SL_BASE_URL` не нужен, сервер выведет ссылки из Host-заголовка.
- **yt-dlp на самой дешёвой машине (shared-cpu-1x 256 МБ) медленный и близок к
  OOM** — держите тесты на VK/прямых ссылках/загрузках, либо поднимите RAM:
  `fly machine update --vm-memory 512` (shared-cpu-1x 512 ≈ $4.38/мес — чуть меньше
  бесплатного $5 с запасом по трафику; shared-cpu-2x уже за пределами free).
  `python:3.12-alpine + ffmpeg` в образе ≈ 350 МБ на диске — с объёмом /data в 1 ГБ
  помещается с запасом.
- `auto_stop_machines = "stop"` экономит кредиты, но остужает комнаты до диска
  (wake-on-request поднимет машину с задержкой ~секунды; WS переподключатся штатно).
  Для непрерывного тест-сеанса: `min_machines_running = 1`.
- **Биллинг-порог**: после исчерпания $5 организация переезжает на платный тариф
  со всего месяца сразу — держите лимиты (комнаты/загрузки) как в `fly.toml`.
- `fly logs` — логи; `fly ssh console` — отладка; `fly volumes` — состояние данных.

## Вариант C. Northflank Sandbox (всегда-он, без sleep)

Бесплатный тариф Sandbox: до $20/мес ресурсов, «always on, no sleeping», 2 сервиса —
карта для регистрации требуют. Ход: New Project → Service → deploy from GitHub
repo (путь `Server/`, Dockerfile подхватится) → добавить **volume**
`soundlink-data`, смонтированный в `/data` → env как в варианте B (плюс
`SL_TRUSTED_PROXIES=10.0.0.0/8` если платформа проксирует внутрь, уточнить в docs)
→ включить custom domain с бесплатным Let's Encrypt от Northflank.
Отдельного TLS-конфига в приложении не нужно (`SL_TLS_MODE=off`).

## Вариант D. Свой домен + любой Linux VPS (максимальное сходство с продом)

Для Oracle Always Free (ARM 4 ядра/24 ГБ, навсегда бесплатно, но регистрационно
капризно) или любой дешёвой VPS — ровно штатный деплой из `Server/README.md` §7:

```bash
git clone https://github.com/GR1D4N/SoundLink && cd SoundLink/Server/deploy
./deploy.sh soundlink.example.com admin@example.com
```

Бесплатный домен для тестов: DuckDNS (или FreeDNS) → A-запись на IP VPS →
Caddy сам получит Let's Encrypt. В облаке обязательно открыть Security Group/ufw
только 22/80/443: сервер внутри compose слушает лишь :8090.

## Сценарий «неделя, 5–10 человек, комнаты + стримы» — что выбрать

Рекомендация: **вариант B (Fly.io)** с двумя отличиями от базового конфига —
машина не должна засыпать между сеансами, и их должна быть ровно одна:

```toml
[[services]]
  auto_stop_machines = "off"            # без cold-start в середине эфира
  min_machines_running = 1
```

```bash
fly deploy --ha=false                   # СТРОГО одна машина: single-node архитектура,
                                        # второй инстанс разделит с первым комнаты и WS-хабы
```

Бюджет недели: 24/7 shared-cpu-1x 256 МБ ≈ **$0.51** + трафик
(10 юзеров × 2 ч × 320 kbps ≈ 20 ГБ ≈ $0.40) — суммарно ~$1 из бесплатных $5/мес.
Live-эфир дешевле VOD: 128 kbps × слушатели. На всякий случай поставьте
месячный бюджет в дашборде — после исчерпания $5 включается платный тариф
за весь месяц, а не только за превышение.

Почему не остальные:
- **cloudflared (A)** — годится на пару дней, если тест-группа терпит «сервер у
  меня на ноуте»: `caffeinate -s ...` от сна, URL меняется при рестарте туннеля.
  На неделю — хрупко, но идеально для первого кросс-теста «Mac ↔ интернет».
- **Render/Railway/Koyeb free** — нет постоянного диска: комнаты, загрузки и
  `secret.key` теряются на снах/деплоях (все билеты инвалидируются), а sleep
  ломает тест «вечером зашёл — комната цела». Koyeb новым аккаунтам закрыт.
- **Northflank (C)** — полноценная альтернатива Fly, если не хочется иметь дело
  с Fly: always-on без сна, volume, свой домен с TLS из коробки.

Первым делом в этом сценарии проверить:
1. два клиента в комнате: play/seek/next синхронно (расхождение часов < ~200 мс),
   добавление трека ссылкой у обоих без перезагрузки очереди (коалесинг 1.1.1);
2. стрим: эфир с macOS-ведущего на 5–10 слушателей + чат — заодно прогонится
   P1-политика (>20 сообщений подряд → `rate_limited`, игнор бэкоффа → кик 60 с,
   аудио не трогается);
3. обрыв ведущего на 20–40 с (авиарежим) — инджест возвращается в рамках
   `SL_STREAM_GRACE` (45 с), слушатели не теряют комнату;
4. рестарт приложения/машины посреди комнаты — состояние восстанавливается с диска.

## Что проверить после деплоя (любой вариант)

```bash
S=https://<ваш-адрес>
curl -s $S/api/v1/info | jq          # product=soundlink-server, version=1.1.1, features
curl -s $S/healthz | jq              # ok:true, checks.ytDlp — false там, где нет yt-dlp (Fly без апгрейда)
bash Server/Scripts/smoke.sh         # локальный прогон с SL_ALLOW_PRIVATE_SOURCES=1
```

В клиенте (macOS/Windows): создать комнату на `https://<ваш-адрес>`,
добавить прямую mp3-ссылку (без yt-dlp надёжнее всего), проверить синхронную
паузу/перемотку у второго клиента, загрузку файла и чат в трансляции (политика
лимита сообщения проверяется так: >20 сообщений подряд → `rate_limited`, игнор
бэкоффа → кик на 60 с).

## Рекомендуемые тестовые лимиты (маленькие ноды)

```
SL_MAX_ROOMS=100  SL_MAX_TRACKS=500  SL_MAX_UPLOAD_MB=25
SL_MAX_ROOM_MEDIA_MB=128  SL_CREATE_PER_HOUR=24  SL_IDLE_TTL=10m
```

## Чего в тестовом контуре сознательно нет

- yt-dlp-тяжёлые сценарии (YouTube/SoundCloud) на машинах ≤512 МБ — тестируйте VK,
  прямые ссылки, HLS-радио и загрузки;
- горизонтального масштабирования — один инстанс и есть архитектура (single-node);
- жёсткого `SL_TRUSTED_PROXIES`: если реверс-прокси платформы известен — пропишите
  его CIDR, иначе все клиенты делят один бакет рейт-лимита по IP.
