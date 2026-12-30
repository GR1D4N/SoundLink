# SoundLink Server

Сервер комнат и живых трансляций: изолированные комнаты с общим плейлистом и
синхронным воспроизведением, эфемерные стрим-комнаты (ретрансляция аудиопотока +
чат), парсинг ссылок, проксирование аудио, WebSocket-синхронизация, HTTPS/WSS.

Стек: Go (статический бинарник, ~10–20 МБ RAM без комнат) + yt-dlp (внешний
резолвер) + gorilla/websocket + autocert (Let's Encrypt).

---

## 1. Схема данных

Track, Playlist и конфиг байт-в-байт совпадают со схемой клиента
(`../MacOS`, `../Windows`).

### Track

```json
{
  "id": "UUIDv4",
  "title": "Название",
  "artist": "Исполнитель",
  "duration": 339,
  "sourceURL": "https://vk.com/audio-2001370911_36370911_%E2%91%A8",
  "streamURL": "только прямые треки; в ответах сервера вычищается",
  "thumbnailURL": "https://...",
  "source": "VK | Youtube | Soundcloud | Direct | Upload | ...",
  "isDirect": false,
  "addedAt": "2026-12-27T07:08:21.352Z"
}
```

### Playlist / конфиг

```json
{
  "format": "soundlink", "version": 1, "exportKind": "library | playlist | tracks",
  "tracks": [ Track ],
  "playlists": [ { "id": "UUID", "name": "...", "trackIDs": ["UUID"], "createdAt": "ISO8601" } ]
}
```

### Playback

Позиция — снапшот `position@updatedAt` («виртуальные часы»). Актуальная позиция:
`position + (now - updatedAt)/1000` при статусе `playing` и слушателях в комнате.
Компенсация задержки: клиент знает `serverTime` из каждого сообщения и оценивает
сдвиг через `ping/pong`.

```json
{ "trackID": "UUID | null", "status": "playing | paused | stopped",
  "position": 12.5, "updatedAt": 1766812345678, "repeat": false }
```

### Room (ответ API)

```json
{
  "id": "kR7f2Qa9Lp3m", "name": "Вечер", "createdAt": "ISO8601", "collaborative": true,
  "tracks": [ Track ], "queue": ["UUID"], "playback": { }
}
```

На диске — та же структура плюс токены и карта загрузок.

---

## 2. Безопасность

- **Ссылка на комнату** — `https://<host>/r/<roomID>#<guestToken>`. Секрет
  (`guestToken`, 24 символа base62) в **фрагменте** URL: не уходит в HTTP-запросах,
  логах прокси и `Referer`. Неверный токен и неизвестный `roomID` дают одинаковый
  `404` — перебор невозможен. API проверяет токен на каждом запросе
  (`Authorization: Bearer` или `?token=`).
- **hostToken** (32 символа base62) выдаётся один раз при создании: полный контроль
  (управление, загрузка, удаление). Хранится только у создателя в `rooms.json`.
- **Режимы доступа**: `collaborative=true` — управляет любой со ссылкой; `false` —
  только `hostToken`, остальные «только слушают».
- **Локальные файлы**: при `SL_ALLOW_LOCAL_FILES=1` хост может добавлять пути к
  файлам самого сервера (`/…`, `~/…`, `file://`), прокси отдаёт их с Range. Флаг
  глобальный, на уровне комнаты не переключается; гостям запрещено. Включать только
  на доверенной установке — даёт доступ ко всем аудиофайлам процесса сервера.
- **Билеты на поток**: AVPlayer не умеет заголовки, поэтому клиент берёт короткий
  подписанный ticket `HMAC-SHA256(secret, room|track|exp)`. Живёт 15 мин, для
  длинного трека продлевается под его длительность. Прямые CDN-URL клиентам не
  отдаются — весь звук через прокси.
- **SSRF**: по умолчанию сервер не соединяется с private/loopback/link-local — ни
  при разборе, ни по клиентским `sourceURL`. Для локальных источников —
  `SL_ALLOW_PRIVATE_SOURCES=1`.
- **yt-dlp через guard-прокси**: yt-dlp резолвит DNS сам, поэтому запускается с
  `--proxy` на внутрипроцессный `netguard.GuardProxy` (CONNECT резолвится и
  проверяется один раз, сокет открывается на проверенный IP). Отключение —
  `SL_YTDLP_PROXY=0`; при `SL_ALLOW_PRIVATE_SOURCES=1` прокси не поднимается.
- **Защита чата** (общая для WS и REST): длина `SL_CHAT_MAX_RUNES` (1000, без
  тихого усечения), token bucket `SL_CHAT_BURST` (20, +1/с), 5 отказов за 15 с —
  мут `SL_CHAT_MUTE` (60 с) и закрытие WS кодом 1008 (`chat_spam`), входы
  `SL_LOGIN_PER_MINUTE` (5/стрим/IP), участников `SL_MAX_STREAM_USERS` (1000),
  live-слушателей `SL_MAX_LIVE_LISTENERS` (2000). Бан чата не трогает аудио.
- **Доверенные прокси**: `X-Forwarded-*` принимаются только из
  `SL_TRUSTED_PROXIES` (CSV CIDR/IP); пусто — берётся TCP-адрес. В docker-стеке —
  сеть Caddy `172.16.0.0/12`.
- **TLS**: `SL_TLS_MODE` = `acme` | `file` | `off`. Секрет подписи —
  `data/secret.key` (0600), создаётся при первом запуске. Query `token`/`t`
  вырезаются из access-лога.
- **Рейт-лимиты и квоты**: создание комнат, парсинг, загрузка — на IP; размеры —
  `SL_MAX_UPLOAD_MB`, `SL_MAX_ROOM_MEDIA_MB`, `SL_MAX_TRACKS` (см. §6).

### Как клиент узнаёт сервер

1. Админ публикует адрес (`https://soundlink.example.com`) — только домен; DNS+TLS
   подтверждают подлинность.
2. При создании комнаты `GET /api/v1/info` проверяет, что это SoundLink.
3. Ответ содержит готовые `shareURL` и `hostToken`; invite-ссылки строятся от
  публичного `SL_BASE_URL`.

---

## 3. REST API

Префикс `/api/v1`. `Content-Type: application/json`. Всё, кроме
`info`/`healthz`/`link` и invite-страниц `/r/`, `/s/`, `/j/`, требует токен.
`ctl` = host всегда, guest — только при `collaborative=true`.

| Метод | Путь | Роль | Назначение |
|---|---|---|---|
| GET  | `/api/v1/info` | — | `{name, version, tls, instanceID, features[], limits:{maxUploadMB, maxTracks}}` |
| GET  | `/api/v1/link` | — | `{baseUrl, joinURL, kinds:["room","stream"], features[]}` |
| GET  | `/healthz` | — | доступность каталога данных + наличие/версия yt-dlp (`checks.ytDlpVersion`); `503` если недоступен |
| POST | `/api/v1/rooms` | — | `{name, collaborative, tracks?, queue?, autoPlay?}` → `201 {room, shareURL, hostToken}` |
| GET  | `/api/v1/rooms/{id}` | любой | `{room, role, serverTime}` |
| DELETE | `/api/v1/rooms/{id}` | host | удалить комнату (+файлы) |
| POST | `/api/v1/rooms/{id}/play` | ctl | `{trackID?, position?}` |
| POST | `/api/v1/rooms/{id}/pause` | ctl | пауза |
| POST | `/api/v1/rooms/{id}/resume` | ctl | снять с паузы |
| POST | `/api/v1/rooms/{id}/seek` | ctl | `{position}` |
| POST | `/api/v1/rooms/{id}/next` · `/prev` | ctl | след./пред. трек |
| POST | `/api/v1/rooms/{id}/repeat` | ctl | `{enabled}` |
| POST | `/api/v1/rooms/{id}/tracks/addURL` | ctl | `{url}` → `202 {accepted, state, queue}`; парсинг в фоне, результат по WS |
| POST | `/api/v1/rooms/{id}/tracks/add` | ctl | `{tracks:[Track]}` → `{added, state, queue}` |
| DELETE | `/api/v1/rooms/{id}/tracks/{trackID}` | ctl | убрать трек |
| POST | `/api/v1/rooms/{id}/removeTracks` | ctl | `{trackIDs:[…]}` — пакетное удаление (текущий снимается) |
| POST | `/api/v1/rooms/{id}/clearQueue` | ctl | очистить очередь, остановить транспорт |
| POST | `/api/v1/rooms/{id}/queue/reorder` | ctl | `{queue:[trackID…]}` |
| POST | `/api/v1/rooms/{id}/upload?title=&artist=&duration=` | host | сырые байты → `{track}`; пишем потоком, лимиты из §2 |
| GET  | `/api/v1/rooms/{id}/ticket?trackID=[&fresh=1]` | любой | `{url, expiresIn, serverTime}`; `fresh=1` сбрасывает кэш CDN-URL (после `source_unavailable`) |
| GET  | `/stream/{id}/{trackID}?exp=&t=` | билет | аудио-прокси: Range, 206/416; HLS переписан. `503 upstream_not_ready` (+Retry-After) — повторить; `502 source_unavailable` — нужен `fresh=1`; upstream-403 наружу не отдаётся |
| GET  | `/stream/{id}/{trackID}/uri?u=&exp=&t=` | подпись | сегмент/ключ/вложенный плейлист HLS |
| WS   | `/api/v1/rooms/{id}/ws` | любой | см. §4 |

**Асинхронный разбор.** `addURL` отвечает `202` сразу; парсинг в фоне, результат —
по WS (`queue` → `state`), ошибка — `{"type":"error","code":"extract_failed"}`.
Пустая остановленная комната стартует сама при первой пачке треков. Поддержаны
прямые потоки (включая Icecast `audio/mpeg`), VK (нативно, без yt-dlp), HLS
(плейлист переписан через подписанные `/uri`), конфиги `.link`/`.lp`/`.json`.
Локальные пути — только при `SL_ALLOW_LOCAL_FILES=1` и от хоста. Файлы-плейлисты
`.m3u`/`.pls` не поддерживаются (`extract_failed`).

**Прогрев источника.** Свежий URL YouTube CDN первые ~1–2 с отвечает `403`,
поэтому после резолва сервер зондирует его `Range: bytes=0-0` (backoff до 6 с) и
кеширует только готовый; на `403` уже прогретого — сначала повторяет тот же URL,
потом перерезолвит. Текущий и следующий треки прогреваются в фоне.

### Трансляции (STREAM'S)

Стрим-комната существует на время эфира и удаляется после.

| Метод | Путь | Роль | Назначение |
|---|---|---|---|
| POST | `/api/v1/streams` | — | `{name}` → `201 {stream, shareURL, hostToken}` |
| GET  | `/api/v1/streams/{id}` | любой | `{stream, role, nick, users, serverTime}` |
| DELETE | `/api/v1/streams/{id}` · POST `/stop` | host | завершить эфир, удалить комнату (+чат, токены) |
| POST | `/api/v1/streams/{id}/login` | guest/host | `{nick}` → `{token, nick, role}`; ник ≤15 рун; `409 nick_taken`, `429 rate_limited`, `507 stream_full` |
| GET  | `/api/v1/streams/{id}/chat` | любой | `{messages:[…]}` |
| POST | `/api/v1/streams/{id}/chat` | user/host | `{text}` → `201`; `400 chat_too_long`, `429 rate_limited`, `403 chat_muted` (политика §2) |
| DELETE | `/api/v1/streams/{id}/chat/{messageID}` | host | удалить сообщение у всех |
| GET  | `/api/v1/streams/{id}/ticket` | любой | `{url, expiresIn, live, audio}`; `audio` — есть ли свежие кадры |
| GET  | `/stream/{id}/live?exp=&t=` | билет | непрерывный ADTS AAC; нет слотов → `503 listeners_full` + `Retry-After: 10` |
| WS | `/api/v1/streams/{id}/ingest` | host | бинарные ADTS-кадры от стримера |
| WS | `/api/v1/streams/{id}/ws` | любой | чат и статус |
| GET | `/s/{id}` · `/j/{id}` | — | invite-страница; `/j` сам определяет комнату/стрим |

**Поток.** Клиент кодирует вход в AAC (ADTS) и шлёт кадрами по ingest-WS; сервер
хранит хвост 32 КБ и ретранслирует всем HTTP-слушателям без перекодирования
(медленные пропускают кадры). `GET /api/v1/link` даёт канонический адрес, чтобы
клиент не угадывал тип ссылки. Пропал ingest → комната удаляется через
`SL_STREAM_GRACE` (45 с), если стример не переподключился. Ники — HMAC-хеши
токенов; `data/streams/<id>.json` (0600) живёт только во время эфира.

**Чат (WS).** `welcome` — история и роль; `chat` — `{id,nick,text,at,host}`;
`status` — `{live,listeners}`; `presence` — число слушателей; `ended` — эфир
завершён. Стример пишет под ником=названию (`host:true`). Ошибки: `chat_too_long`,
`rate_limited` (`retryAfter` мс), `chat_kicked` + код 1008 (`chat_spam`), затем
`chat_muted` до конца мута. История — последние 300 сообщений, на диск с дебаунсом
2 с. Медленный чат-клиент отключается, а не копит буфер.

Ошибки REST: `{error, message}` с кодами `forbidden`(403) / `not_found`(404) /
`bad_request`(400) / `rate_limited`(429) / `extract_failed`(502) /
`nick_taken`(409) / `chat_too_long`(400) / `chat_muted`(403) /
`stream_full`(507) / `listeners_full`(503).

---

## 4. WebSocket-протокол комнат

`wss://<host>/api/v1/rooms/{id}/ws`, токен в `Authorization: Bearer`
(браузеры — `?token=`, прокси вырезает его из лога). Сервер сразу шлёт `welcome`,
далее двунаправленный JSON по строкам.

**Сервер → клиент**

```jsonc
{"type":"welcome","role":"host","room":{…},"serverTime":…,"ticketTTL":900}
{"type":"state","playback":{…},"queue":["id"],"queueRev":7,"serverTime":…,"listeners":3}
{"type":"queue","tracks":[Track],"queue":["id"],"queueRev":8}
{"type":"presence","listeners":4}
{"type":"ack","ref":"c-uuid","name":"seek","serverTime":…}
{"type":"pong","clientTime":123,"serverTime":…}
{"type":"error","ref":"…","code":"forbidden","message":"…"}
```

**Клиент → сервер**

```jsonc
{"type":"ping","clientTime":123}
{"type":"cmd","ref":"c-uuid","name":"seek","args":{"position":42.5}}
{"type":"cmd","ref":"c-uuid","name":"addURL","args":{"url":"https://…"}}
```

Имена `cmd` совпадают с REST-действиями
(`play,pause,resume,seek,next,prev,repeat,addURL,addTracks,removeTrack,removeTracks,clearQueue,reorder`).
После применения отправитель получает `ack` со своим `ref`; всем (включая
отправителя) уходит `state`/`queue` без `ref`.

**Коалесинг.** Первая после затишья мутация рассылается сразу, последующие в окне
`SL_BROADCAST_COALESCE` (120 мс) схлопываются в самые свежие снимки (`queue` перед
`state`); `presence` не коалесится. `queueRev` монотонна — устаревшие ревизии
клиент игнорирует.

**Часы.** Клиент каждые ~15 с шлёт `ping`; `offset = serverTime - (clientTime + rtt/2)`,
позиция — `playback.position + max(0, nowLocal+offset - playback.updatedAt)/1000`.

**Очередь** авторитетна на сервере; переход по концу трека и `next/prev` выполняет
сервер (тики только у активных комнат), клиенты лишь проецируют состояние.
Громкость/mute — локально.

---

## 5. Комнаты: сон и масштабирование

- **Изоляция.** Каждая комната — отдельный домен: `data/rooms/<id>.json`, своя
  очередь, билеты, WS-хаб. «A» и «B» независимы.
- **Сон.** При 0 слушателей часы замораживаются, кэш CDN-URL сбрасывается; через
  `SL_IDLE_TTL` (10 мин) комната выгружается на диск. Любое обращение будит её,
  `resume` продолжает с той же позиции.
- **LRU.** В памяти держится до `SL_MAX_ROOMS` (500) комнат; самая давно не
  использовавшаяся прозрачно выгружается (состояние уже на диске).
- **Single-node.** Состояние в памяти инстанса, на диск — персистентная копия.
  Межпроцессной синхронизации нет, поэтому: несколько инстансов за одним
  балансировщиком комнату **не** делят; общий том `data/` между инстансами
  небезопасен; масштабирование — независимые инстансы под разные домены или
  непересекающиеся группы комнат.
- **Парсинг.** `yt-dlp -J --no-playlist -f "bestaudio[ext=m4a]/…"` для одиночных
  ссылок, `-J` (до `SL_MAX_PLAYLIST`) для плейлистов; при guard-прокси добавляется
  `--proxy`. VK — нативно. Результат кэшируется на 20 мин, затем URL прогревается.
  Локальные файлы физически на инстансе — другой увидит их только при общем томе.

---

## 6. Конфигурация (env)

| Переменная | По умолчанию | Значение |
|---|---|---|
| `SL_ADDR` | `:8090` | listen-адрес HTTP |
| `SL_BASE_URL` | из Host | публичный URL для share-ссылок |
| `SL_DATA_DIR` | `./data` | комнаты, загрузки, secret |
| `SL_INSTANCE_ID` | `hostname` | идентификатор инстанса |
| `SL_IDLE_TTL` | `10m` | таймаут сна комнаты |
| `SL_TICKET_TTL` | `15m` | срок билета (продлевается под длинный трек) |
| `SL_TLS_MODE` | `off` | `off` \| `acme` \| `file` |
| `SL_ACME_DOMAINS` / `SL_ACME_EMAIL` | — | домены и e-mail Let's Encrypt |
| `SL_TLS_CERT` / `SL_TLS_KEY` | — | файлы в режиме `file` |
| `SL_HTTPS_ADDR` | `:443` | TLS-лист (для HTTP-01 нужен доступ к :80) |
| `SL_YTDLP_PATH` | `yt-dlp` | путь к бинарнику |
| `SL_VK_LOGIN_BASE` / `SL_VK_API_BASE` | — | подмена адресов VK (тесты) |
| `SL_MAX_PLAYLIST` | `300` | лимит треков из плейлиста |
| `SL_MAX_TRACKS` | `1000` | лимит треков в комнате |
| `SL_MAX_UPLOAD_MB` | `100` | размер одного загружаемого файла |
| `SL_UPLOAD_PER_HOUR` | `60` | рейт-лимит загрузок с IP |
| `SL_MAX_ROOM_MEDIA_MB` | `512` | квота медиа на комнату, МБ |
| `SL_MAX_ROOMS` | `500` | комнат в памяти, лишние — LRU |
| `SL_CREATE_PER_HOUR` | `12` | рейт-лимит создания комнат с IP |
| `SL_EXTRACT_PER_MINUTE` | `30` | рейт-лимит парсинга с IP |
| `SL_CHAT_MAX_RUNES` | `1000` | лимит длины сообщения чата |
| `SL_CHAT_BURST` | `20` | token bucket чата (`0` — выкл) |
| `SL_CHAT_MUTE` | `60s` | мут после 5 отказов за 15 с |
| `SL_LOGIN_PER_MINUTE` | `5` | входов в чат/мин на стрим+IP |
| `SL_MAX_STREAM_USERS` | `1000` | залогиненных ников (`0` — безлимит) |
| `SL_MAX_LIVE_LISTENERS` | `2000` | одновременных live-слушателей (`0` — безлимит) |
| `SL_CHAT_SAVE_DEBOUNCE` | `2s` | окно схлопывания записей стрима |
| `SL_STREAM_GRACE` | `45s` | grace на переподключение вещателя |
| `SL_BROADCAST_COALESCE` | `120ms` | окно коалесинга `state`/`queue` (`0` — выкл) |
| `SL_SHUTDOWN_TIMEOUT` | `10s` | бюджет graceful shutdown |
| `SL_YTDLP_PROXY` | `true` | прогонять yt-dlp через guard-прокси |
| `SL_CORS_ORIGIN` | `*` | `Access-Control-Allow-Origin` |
| `SL_TRUSTED_PROXIES` | пусто | CSV CIDR/IP для `X-Forwarded-*` |
| `SL_ALLOW_PRIVATE_SOURCES` | `false` | разрешить private/loopback/link-local |
| `SL_LOG_REQUESTS` | `off` | access-лог без query-строки |
| `SL_ALLOW_LOCAL_FILES` | `false` | читать аудио с диска сервера (доверенная установка) |

---

## 7. Запуск и деплой

### Разработка

```bash
cd Server
Scripts/build.sh            # → bin/soundlink-server (2-й аргумент: arm64|amd64)
Scripts/run.sh              # http://127.0.0.1:8090, TLS off
SL_ALLOW_LOCAL_FILES=1 Scripts/run.sh       # + локальные файлы на сервере
SL_ALLOW_PRIVATE_SOURCES=1 Scripts/run.sh   # + источники 127.0.0.1 (smoke)
```

Нужны Go 1.27+ и `yt-dlp` в PATH для внешних сайтов (VK, прямые ссылки и конфиги
работают без него).

### Остановка

По `SIGINT`/`SIGTERM` в рамках `SL_SHUTDOWN_TIMEOUT` сервер останавливает все
HTTP-листенеры, освобождает guard-прокси, удаляет эфемерные трансляции и сбрасывает
комнаты на диск.

### Прод (Docker + Caddy = авто-HTTPS)

```bash
cd Server/deploy
./deploy.sh soundlink.example.com admin@example.com
```

Скрипт пишет `.env`, собирает и поднимает Go-сервер + Caddy (Let's Encrypt), ждёт
healthcheck (до 3 мин), печатает адреса. Нужны свободные 80/443; сервер слушает
`:8090` внутри compose-сети, Caddy стартует после `healthy`. Логи:
`docker compose logs -f`. `SL_TRUSTED_PROXIES` по умолчанию — сеть Caddy
`172.16.0.0/12`; если спереди ещё балансировщик/CDN — добавьте его CIDR.

Образ создаёт `/data` от имени `soundlink` (uid 10001). Если том остался от старой
версии и принадлежит root:

```bash
docker compose run --rm --user root --entrypoint chown server -R 10001:10001 /data
```

Ручной TLS без Caddy (ACME нужен порт 80, поэтому `SL_ADDR=:80`):

```bash
docker run -d --name soundlink-server -p 80:80 -p 443:443 \
  -v soundlink-data:/data -e SL_TLS_MODE=acme -e SL_ADDR=:80 \
  -e SL_ACME_DOMAINS=soundlink.example.com -e SL_ACME_EMAIL=admin@example.com \
  soundlink/server:latest
```

### Тестовый деплой без своего сервера

Fly.io, cloudflared-туннель, Northflank, Oracle Free —
[docs/deploy-test-hosting.md](../docs/deploy-test-hosting.md). Serverless (Vercel и
т. п.) не подходит: нужны долгоживущие WS, фоновые тики, постоянный диск и subprocess
yt-dlp.

### Smoke-тест без клиента

```bash
S=http://127.0.0.1:8090
RES=$(curl -s -X POST $S/api/v1/rooms -H 'Content-Type: application/json' \
      -d '{"name":"тест","collaborative":true}')
R=$(echo "$RES" | jq -r .room.id); T=$(echo "$RES" | jq -r .hostToken)
curl -s -X POST $S/api/v1/rooms/$R/tracks/addURL -H "Authorization: Bearer $T" \
     -H 'Content-Type: application/json' -d '{"url":"https://…"}'
```

Полный сценарий с WS — `Scripts/smoke.sh` (поднимает локальный `http.server`,
поэтому нужен `SL_ALLOW_PRIVATE_SOURCES=1`; в этом же режиме не поднимается
guard-прокси). Политика чата скриптом не покрывается — она в тестах `internal/server`.

---

## 8. Исходники

```
cmd/server/main.go    запуск, конфигурация, graceful shutdown
internal/config/      env → Config
internal/model/       Track/Playlist/Playback/Room — единая схема с клиентом
internal/room/        комната (транспорт, очередь, права) + manager (реестр, сон,
                      персистентность, HMAC-билеты)
internal/stream/      эфемерная стрим-комната: ники/HMAC, чат, билеты, дебаунс записей
internal/extract/     yt-dlp, direct-probe, HLS-детект, .link → []Track
internal/netguard/    SSRF-guard: guarded-клиент/dialer + loopback guard-прокси
internal/server/      роутер, REST, WS-хабы, политика чата, аудиорелей, медиа-прокси,
                      HLS-перезапись, TLS
```

Тесты: `go test ./...` (race — `make test-race`): права, транспорт, парсеры,
билеты, e2e-стриминг на httptest, чат/логины/ёмкости, rate limiter, дебаунс,
guard-прокси, коалесинг.
