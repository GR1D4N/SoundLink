# SoundLink Server

Лёгкий сервер «комнат» и живых трансляций для SoundLink: изолированные комнаты с
общим плейлистом и синхронизированным воспроизведением, эфемерные стримерские
комнаты (аудиопоток от клиента ретранслируется всем слушателям, есть чат с
никами и защищённое хранение токенов), парсинг ссылок (`yt-dlp` + нативный клиент
VK Музыки), проксирование аудиопотока, WebSocket-синхронизация состояния, HTTPS/WSS.

Стек: **Go** (статический бинарник, ~10–20 МБ RAM на инстанс без комнат) +
**yt-dlp** (внешний процесс для извлечения аудиопотоков) + **gorilla/websocket** +
**golang.org/x/crypto/ac/autocert** (Let's Encrypt).

---

## 1. Единая JSON-схема данных

Трек, плейлист и конфиг на сервере **байт-в-байт** совпадают со схемой клиента
(`MacOS/Sources/SoundLink/Models.swift`, `library.json` / `.link`-конфиги).

### Track

```json
{
  "id": "UUIDv4",
  "title": "Название",
  "artist": "Исполнитель",
  "duration": 339,
  "sourceURL": "https://vk.com/audio-2001370911_36370911_%E2%91%A8",
  "streamURL": "https://... (только для прямых треков; в ответах сервера вычищается)",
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
  "tracks": [ Track... ],
  "playlists": [ { "id": "UUID", "name": "...", "trackIDs": ["UUID"], "createdAt": "ISO8601" } ]
}
```

### Playback (транSPORT-состояние комнаты)

Позиция хранится как *снапшот* `position@updatedAt` — «виртуальные часы» сервера.
Актуальная позиция: `position + (now - updatedAt)/1000`, пока статус `playing` и
комната активна (в ней есть слушатели). Это даёт компенсацию задержки: клиент знает
`serverTime` из каждого сообщения и оценивает свой часовой сдвиг через `ping/pong`.

```json
{
  "trackID": "UUID | null",
  "status": "playing | paused | stopped",
  "position": 12.5,
  "updatedAt": 1766812345678,
  "repeat": false
}
```

### Room (ответ API; на диске — та же структура + токены и карта загрузок)

```json
{
  "id": "kR7f2Qa9Lp3m",
  "name": "Вечер",
  "createdAt": "ISO8601",
  "collaborative": true,
  "tracks": [ Track... ],
  "queue": ["UUID", "..."],
  "playback": { ... }
}
```

---

## 2. Безопасность и доступ по ссылке

- **Ссылка на комнату** — `https://<хост>/r/<roomID>#<guestToken>`.
  Секрет (`guestToken`, 24 символа base62, ~143 бит энтропии) находится во
  **фрагменте URL**: он не уходит на сервер в HTTP-запросах, не попадает в
  логи reverse-proxy и `Referer`. Без него комната недоступна: API проверяет
  токен на каждом запросе (`Authorization: Bearer` / `?token=`), неизвестный
  `roomID` и неверный токен дают одинаковый `404` — комнаты нельзя перебрать.
- **hostToken** (32 символа base62) выдаётся **один раз** при создании комнаты и
  даёт полный контроль (управление в любом режиме, загрузка файлов, удаление
  комнаты). Хранится только у создателя в приложении (`~/.soundlink`-аналог —
  `~/Library/Application Support/SoundLink/rooms.json`).
- **Режимы доступа**: `collaborative=true` — любой со ссылкой может управлять;
  `collaborative=false` — управление только у holder'а `hostToken`, остальные «только слушают».
- **Локальные файлы (опционально).** При `SL_ALLOW_LOCAL_FILES=1` хост любой
  комнаты может добавлять ссылки на файлы самого сервера (абсолютные пути,
  `~/...`, `file://`), в том числе внутри `.link`-конфигов; прокси отдаёт такой
  файл с Range-поддержкой, как загрузку. Переключателя на уровне комнаты нет —
  режим включается только флагом сервера. Гостям локальные источники запрещены.
  Включайте это только на локальной/доверенной установке — режим даёт доступ к
  аудиофайлам, которые видит процесс сервера.
- **Билеты на поток**: AVPlayer не умеет Authorization-заголовки, поэтому клиент
  запрашивает короткий **подписанный ticket** (`HMAC-SHA256(secret, room|track|exp)`),
  живущий 15 минут. Прямые URL CDN-источников клиентам **не отдаются** — весь
  звук идёт через прокси сервера, источники и реальный адрес сервера за доменом/TLS спрятаны.
- **TLS**: `SL_TLS_MODE=acme` (Let's Encrypt, HTTP→HTTPS редирект), `file`
  (свои сертификат/ключ) или `off` (только для localhost-разработки). WSS —
  то же соединение. Секрет подписи генерируется при первом запуске в
  `data/secret.key` (0600).
- **Рейт-лимиты**: создание комнат и парсинг ссылок ограничены на IP
  (`SL_CREATE_PER_HOUR`, `SL_EXTRACT_PER_MINUTE`), размер загрузки — `SL_MAX_UPLOAD_MB`.

### Как клиент узнаёт сервер

1. Администратор публикует адрес сервера (`https://soundlink.example.com`) —
   только домен, без IP. DNS + TLS подтверждают подлинность.
2. В модалке создания комнаты пользователь вводит этот адрес; `GET /api/v1/info`
   проверяет, что это сервер SoundLink, и показывает имя/версию.
3. Ответ сервера содержит готовые `shareURL` и `hostToken` для созданной комнаты;
   invite-ссылки на комнаты всегда строятся от публичного `SL_BASE_URL`.

---

## 3. REST API (JSON, `Content-Type: application/json`)

Префикс `/api/v1`. Все методы, кроме `info`/`healthz`/`r/`, требуют токен комнаты.

| Метод | Путь | Роль | Назначение |
|---|---|---|---|
| GET  | `/api/v1/info` | — | `{name, version, tls, instanceID, features[]}` |
| GET  | `/api/v1/link` | — | универсальная ссылка сервера: `{baseUrl, joinURL, kinds:["room","stream"], features[]}` |
| GET  | `/healthz` | — | `ok` |
| POST | `/api/v1/rooms` | — | создать комнату: `{name, collaborative, tracks?, queue?}` → `201 {room, shareURL, hostToken}` |
| GET  | `/api/v1/rooms/{id}` | любой токен | `{room, role, serverTime}` (room без полей доступа) |
| DELETE | `/api/v1/rooms/{id}` | host | удалить комнату (+файлы) |
| POST | `/api/v1/rooms/{id}/play` | ctl | `{trackID?, position?}` — играть трек (по умолчанию текущий) |
| POST | `/api/v1/rooms/{id}/pause` | ctl | пауза |
| POST | `/api/v1/rooms/{id}/resume` | ctl | снять с паузы |
| POST | `/api/v1/rooms/{id}/seek` | ctl | `{position: 42.5}` |
| POST | `/api/v1/rooms/{id}/next` | ctl | следующий трек |
| POST | `/api/v1/rooms/{id}/prev` | ctl | предыдущий (или в начало) |
| POST | `/api/v1/rooms/{id}/repeat` | ctl | `{enabled: bool}` |
| POST | `/api/v1/rooms/{id}/tracks/addURL` | ctl | `{url}` → **202 `{status:"accepted"}`**; сервер парсит источник в фоне (yt-dlp/probe/конфиг; при `SL_ALLOW_LOCAL_FILES=1` — ещё и путь на сервере), результат приходит всем слушателям по WebSocket (`queue`/`state`), ошибки — сообщением `error` с `code:"extract_failed"` |
| POST | `/api/v1/rooms/{id}/tracks/add` | ctl | `{tracks:[Track], queue?}` — готовые треки (клиентский конфиг/плейлист) → `{tracks}`; локальные `sourceURL` принимаются при `SL_ALLOW_LOCAL_FILES=1` только от хоста |
| DELETE | `/api/v1/rooms/{id}/tracks/{trackID}` | ctl | убрать трек из комнаты |
| POST | `/api/v1/rooms/{id}/queue/reorder` | ctl | `{queue:[trackID...]}` |
| POST | `/api/v1/rooms/{id}/upload?title=&artist=&duration=` | host | тело = сырые байды аудио (`application/octet-stream`) → `{track}` (сервер сохраняет файл, `source=Upload`) |
| GET  | `/api/v1/rooms/{id}/ticket?trackID=` | любой токен | `{url, expiresIn}` — подписанный билет на поток |
| GET  | `/stream/{id}/{trackID}?exp=&t=` | билет | аудио-прокси: Range-запросы, перемотка, 206/416; для HLS — переписанный плейлист |
| GET  | `/stream/{id}/{trackID}/uri?u=&exp=&t=` | подпись | сегмент/ключ/вложенный плейлист HLS (подписывает сервер при перезаписи) |
| WS   | `/api/v1/rooms/{id}/ws?token=` | любой токен | см. раздел 4 |

### Живые трансляции (STREAM'S)

Стримерская комната создаётся на время эфира и удаляется вместе со всеми
метаданными после его окончания.

| Метод | Путь | Роль | Назначение |
|---|---|---|---|
| POST | `/api/v1/streams` | — | создать трансляцию: `{name}` → `201 {stream, shareURL, hostToken}` |
| GET | `/api/v1/streams/{id}` | любой токен | `{stream, role, nick, users, serverTime}` |
| DELETE | `/api/v1/streams/{id}` | host | завершить эфир и удалить комнату (+история чата, токены) |
| POST | `/api/v1/streams/{id}/stop` | host | то же, что DELETE |
| POST | `/api/v1/streams/{id}/login` | guest/host | `{nick}` → `{token, nick, role:"user"}`; занятый ник → `409 nick_taken` |
| GET | `/api/v1/streams/{id}/chat` | любой токен | история чата `{messages:[...]}` |
| POST | `/api/v1/streams/{id}/chat` | user/host | `{text}` → `{message}` (REST-резерв для чата) |
| DELETE | `/api/v1/streams/{id}/chat/{messageID}` | host | удалить сообщение из истории и у всех клиентов |
| GET | `/api/v1/streams/{id}/ticket` | любой токен | `{url, expiresIn, live}` — билет на прослушивание |
| GET | `/stream/{id}/live?exp=&t=` | билет | непрерывный ADTS AAC поток (`audio/aac`) |
| WS | `/api/v1/streams/{id}/ingest?token=host` | host | бинарные кадры ADTS AAC от стримера |
| WS | `/api/v1/streams/{id}/ws?token=` | любой токен | чат и статус эфира |
| GET | `/s/{id}` · `/j/{id}` | — | invite-страница; `/j` сам решает, комната это или стрим |

**Ссылки и безопасность.** Ссылка на эфир — `https://<host>/s/<streamID>#<guestToken>`
(секрет — во фрагменте URL). `hostToken` выдаётся один раз при создании и даёт
право передавать звук и завершить эфир. Ники слушателей хранятся как HMAC-SHA256
хеши токенов, чат и метаданные пишутся в `data/streams/<id>.json` с правами `0600`
только пока эфир жив. `GET /api/v1/link` отдаёт канонический публичный адрес
сервера и универсальный префикс `/j`, поэтому клиенту не нужно угадывать, какая
ссылка перед ним: сервер сам разрешает её в комнату или трансляцию.

**Поток.** Клиент захватывает выбранный аудиовход через `AVAudioEngine`, кодирует
его в AAC (ADTS) и шлёт бинарными кадрами по ingest-WebSocket. Сервер хранит
небольшой хвост (96 КБ) и ретранслирует кадры всем HTTP-слушателям без
перекодирования; медленные клиенты пропускают кадры, а не тормозят эфир. AVPlayer
играет `audio/aac` напрямую, пауза у слушателя прекращает чтение потока.

**Чат.** `welcome` отдаёт историю и роль, `chat` — новое сообщение
`{id,nick,text,at,host}`, `status` — `{live,listeners}`, `presence` — число
слушателей, `ended` — эфир завершён (комната удаляется). Стример пишет под ником,
равным названию трансляции (`host:true`), остальные — под ником, заявленным через
`login`. Если ingest пропал (обрыв сети), комната помечается неактивной и
удаляется автоматически через 15 секунд, если стример не переподключился.

`ctl` = host всегда; guest — только при `collaborative=true`. Ошибки:
`{ "error": "forbidden|not_found|bad_request|rate_limited|extract_failed", "message": "..." }`
(403 / 404 / 400 / 429 / 502).

**Асинхронный разбор источников.** `tracks/addURL` отвечает `202` сразу (yt-dlp и
проверка потоков иногда занимают десятки секунд), парсинг идёт в фоне: результат
появляется у всех слушателей через WebSocket (`queue`, затем `state`), а неудача —
сообщением `{"type":"error","code":"extract_failed","message":"..."}`. Если очередь
была пуста и комната остановлена, первая же добавленная пачка треков автоматически
запускает воспроизведение. Поддерживаются прямые аудиопотоки (включая Icecast-радио
`audio/mpeg`), **VK Музыка** (публичные треки и плейлисты через нативный клиент VK с
анонимным токеном, без cookies и аккаунта — `yt-dlp` для VK-аудио не используется),
**HLS** — плейлист (`*.m3u8`, в т.ч. живое радио) переписывается
прокси: сегменты, ключи и вложенные плейлисты идут через подписанные URL
`/stream/{room}/{track}/uri`, так что исходный CDN клиенту не виден. Конфиги
`.link`/`.lp`/`.json` (и JSON-ответы без расширения) объединяют все свои плейлисты
в один список без дублей; треки с локальными путями (`/…`, `file://…`) в обычном
режиме не поддерживаются и отбрасываются. При `SL_ALLOW_LOCAL_FILES=1` существующие
на сервере локальные аудиофайлы сохраняются и играются через прокси, а
отсутствующие/неподдерживаемые пропускаются, не ломая импорт. Можно также передать
в `addURL` путь к локальному `.link`-конфигу. Не поддерживаются только
файлы-плейлисты `.m3u`/`.pls` — вернётся `extract_failed` с пояснением.

---

## 4. WebSocket-протокол синхронизации

Подключение: `wss://<host>/api/v1/rooms/{id}/ws?token=<токен>`. Сервер сразу шлёт
`welcome` (полный снимок). Дальше — двунаправленный JSON по строкам:

**Сервер → клиент**

```jsonc
{"type":"welcome","role":"host","room":{...},"serverTime":1766812345678,"ticketTTL":900}
{"type":"state","playback":{...},"queue":["id",...],"queueRev":7,"serverTime":...,"listeners":3,"ref":null}
{"type":"queue","tracks":[Track...],"queue":["id",...],"queueRev":8}
{"type":"presence","listeners":4}
{"type":"pong","clientTime":123,"serverTime":1766812345700}
{"type":"error","ref":"...","code":"forbidden","message":"..."}
```

**Клиент → сервер**

```jsonc
{"type":"ping","clientTime":123}
{"type":"cmd","ref":"c-uuid","name":"seek","args":{"position":42.5}}
{"type":"cmd","ref":"c-uuid","name":"addURL","args":{"url":"https://..."}}
```

Имена `cmd` совпадают с REST-действиями (`play,pause,resume,seek,next,prev,repeat,addURL,addTracks,removeTrack,reorder`).
После применения команды сервер рассылает всем `state` (или `queue`, если изменилась
очередь) с исходным `ref` — отправитель подтверждён, остальные обновляются тем же сообщением.

**Синхронизация часов.** Клиент каждые ~15 с шлёт `ping`; по `pong` считает
сдвиг `offset = serverTime - (clientTimeSend + rtt/2)` и отображает позицию:
`pos = playback.position + max(0, nowLocal+offset - playback.updatedAt)/1000`.

**Порядок треков.** Очередь комнаты (`queue`) — авторитетная, хранится на сервере;
переход по концу трека и `next/prev` выполняет сервер (тики только у активных
комнат), клиенты лишь проецируют состояние на `AVPlayer`. Громкость/mute — только локально.

---

## 5. Комнаты: изоляция, масштабирование, сон

- Каждая комната — самостоятельный домен: свой файл `data/rooms/<id>.json`, своя
  очередь, свои билеты и WS-хаб. Комнаты не разделяют состояния — «A» и «B»
  работают независимо.
- **Сон от бездействия.** В комнате с 0 слушателей часы воспроизведения
  замораживаются (позиция фиксируется снапшотом), кэш извлечённых CDN-URL
  сбрасывается; через `SL_IDLE_TTL` (по умолчанию 10 мин) комната выгружается из
  памяти на диск. Любое обращение будит её — `resume` продолжает с той же позиции.
- **Горизонтальное масштабирование.** Инстансы идентичны (конфиг — только env).
  Варианты: (1) несколько инстансов за L7-балансировщиком с **hash-by-room**
  (prehash по первому сегменту пути `/r/`, `/api/v1/rooms/`, `/stream/` — комнаты
  всегда маршрутизируются на «свой» инстанс, sticky не нужен); (2) общий том
  `data/` для отказоустойчивости — комнаты перезагружаются с диска;
  (3) независимые инстансы под разные группы комнат (разные домены).
- **Парсинг.** `yt-dlp -J -f bestaudio/best --no-playlist` для одиночных ссылок и
  `-J` (до `SL_MAX_PLAYLIST` треков) для плейлистов; VK Музыка парсится нативно
  (`audio.getById` / `audio.getPlaylistById` через анонимный токен веб-клиента, как
  в приложении); прямые ссылки проверяются
  HEAD/GET-пробом по `Content-Type`/расширению; `.link`-конфиги и JSON читаются
  напрямую. При `SL_ALLOW_LOCAL_FILES=1` локальные пути проверяются по диску
  сервера (файл обязан существовать и быть аудио) и принимаются от хоста комнаты.
  Результат кешируется в памяти на 20 мин и обновляется при 403/410. Локальные
  файлы физически лежат на конкретном инстансе — при горизонтальном масштабировании
  они доступны только там, где смонтирован каталог с музыкой.

## 6. Конфигурация (env)

| Переменная | По умолчанию | Значение |
|---|---|---|
| `SL_ADDR` | `:8090` | listen-адрес HTTP |
| `SL_BASE_URL` | из Host-заголовка | публичный базовый URL для share-ссылок |
| `SL_DATA_DIR` | `./data` | комнаты, загрузки, secret |
| `SL_INSTANCE_ID` | `hostname` | идентификатор инстанса |
| `SL_IDLE_TTL` | `10m` | таймаут сна комнаты |
| `SL_TICKET_TTL` | `15m` | срок подписанного билета на поток |
| `SL_TLS_MODE` | `off` | `off` \| `acme` \| `file` |
| `SL_ACME_DOMAINS` / `SL_ACME_EMAIL` | — | домены и e-mail для Let's Encrypt |
| `SL_TLS_CERT` / `SL_TLS_KEY` | — | файлы сертификата в режиме `file` |
| `SL_HTTPS_ADDR` | `:443` | адрес TLS-листа (для HTTP-01 нужен доступ с :80) |
| `SL_YTDLP_PATH` | `yt-dlp` (ищем в PATH) | путь к бинарнику |
| `SL_VK_LOGIN_BASE` / `SL_VK_API_BASE` | — | подмена адресов VK для mock-сервера (тесты) |
| `SL_MAX_PLAYLIST` | `300` | лимит треков из плейлиста |
| `SL_MAX_UPLOAD_MB` | `100` | лимит загружаемого аудио |
| `SL_CREATE_PER_HOUR` | `12` | рейт-лимит создания комнат с IP |
| `SL_EXTRACT_PER_MINUTE` | `30` | рейт-лимит парсинга с IP |
| `SL_CORS_ORIGIN` | `*` | `Access-Control-Allow-Origin` для API |
| `SL_ALLOW_LOCAL_FILES` | `false` | разрешить хостам комнат читать аудио с диска сервера (только локальная/доверенная установка) |

## 7. Запуск и деплой

### Разработка (macOS/Linux)

```bash
cd Server
Scripts/build.sh              # → bin/soundlink-server
Scripts/run.sh                # http://127.0.0.1:8090, TLS off
SL_ALLOW_LOCAL_FILES=1 Scripts/run.sh   # + локальные файлы на сервере
```

Требования: Go 1.24+, `yt-dlp` в PATH для внешних сайтов (VK Музыка, прямые ссылки
и конфиги работают без него).

### Прод, одной командой (Docker + Caddy = автоматический HTTPS)

```bash
cd Server/deploy
./deploy.sh soundlink.example.com admin@example.com
```

Скрипт создаёт `.env`, поднимает `docker compose` (сервер + Caddy с Let's Encrypt).
Сервер доступен по `https://soundlink.example.com`, в контейнере TLS off — 
терминацию делает Caddy. Логи: `docker compose logs -f server`.

Ручной TLS на самом сервере (без Caddy):

```bash
docker run -d --name soundlink-server -p 80:80 -p 443:443 \
  -v soundlink-data:/data -e SL_TLS_MODE=acme \
  -e SL_ACME_DOMAINS=soundlink.example.com -e SL_ACME_EMAIL=admin@example.com \
  soundlink/server:latest
```

### Smoke-тест без клиента

```bash
S=http://127.0.0.1:8090
RES=$(curl -s -X POST $S/api/v1/rooms -H 'Content-Type: application/json' \
      -d '{"name":"тест","collaborative":true}')
R=$(echo "$RES" | jq -r .room.id); T=$(echo "$RES" | jq -r .hostToken)
curl -s -X POST $S/api/v1/rooms/$R/tracks/addURL -H "Authorization: Bearer $T" \
     -H 'Content-Type: application/json' -d '{"url":"https://www.youtube.com/watch?v=..."}'
```

(полный сценарий с WS-синхронизацией — в `Scripts/smoke.sh`)

## 8. Исходники

```
cmd/server/main.go        запуск, сборка конфигурации, graceful shutdown
internal/config/          env → Config
internal/model/           Track/Playlist/Playback/Room — единая схема с клиентом
internal/room/            комната: транспорт, очередь, права; manager: реестр, сон,
                          персистентность, HMAC-билеты
internal/stream/          эфемерная стримерская комната: ники/HMAC, чат, билеты, файл 0600
internal/extract/         yt-dlp, direct-probe, HLS-детект, .link-конфиги → []Track
internal/server/          роутер, REST, WS-хабы (комнаты и стримы), аудиорелей,
                          медиа-прокси, HLS-перезапись (hls.go), TLS
```

Тесты: `go test ./...` (права, транспорт, парсеры, билеты, e2e-стриминг на httptest).
