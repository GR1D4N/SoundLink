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
  запрашивает короткий **подписанный ticket** (`HMAC-SHA256(secret, room|track|exp)`).
  По умолчанию он живёт 15 минут; если трек длиннее, срок автоматически
  продлевается под его длительность (с запасом) в пределах верхнего лимита.
  Прямые URL CDN-источников клиентам **не отдаются** — весь звук идёт через прокси
  сервера, источники и реальный адрес сервера за доменом/TLS спрятаны.
- **Токены WebSocket.** Клиент передаёт токен в заголовке `Authorization: Bearer …`
  (рекомендуемый способ); для браузеров, которые не умеют заголовки при открытии
  WS, остаётся `?token=`. Query-параметры `token` и `t` вырезаются из access-лога
  reverse-proxy.
- **Исходящие соединения (SSRF).** По умолчанию сервер не соединяется с
  private/loopback/link-local адресами — ни при разборе ссылок, ни при клиентских
  `sourceURL`. Для локальной разработки и smoke-тестов с источником на
  `127.0.0.1` включите `SL_ALLOW_PRIVATE_SOURCES=1`.
- **Доверенные прокси.** `X-Forwarded-For`/`X-Forwarded-Host` принимаются только
  от адресов из `SL_TRUSTED_PROXIES` (CSV CIDR/IP); при пустом значении заголовки
  игнорируются, и адрес клиента берётся из TCP-соединения. В docker-стеке
  доверенной считается сеть Caddy — `172.16.0.0/12`.
- **TLS**: `SL_TLS_MODE=acme` (Let's Encrypt, HTTP→HTTPS редирект), `file`
  (свои сертификат/ключ) или `off` (только для localhost-разработки). WSS —
  то же соединение. Секрет подписи генерируется при первом запуске в
  `data/secret.key` (0600).
- **Рейт-лимиты**: создание комнат, парсинг ссылок и загрузка файлов ограничены
  на IP (`SL_CREATE_PER_HOUR`, `SL_EXTRACT_PER_MINUTE`, `SL_UPLOAD_PER_HOUR`),
  размер одного файла — `SL_MAX_UPLOAD_MB`, суммарная квота медиа комнаты —
  `SL_MAX_ROOM_MEDIA_MB`, число треков в комнате — `SL_MAX_TRACKS`.
- **Загрузки файлов.** Хост отправляет сырые байты в `POST /upload`; сервер пишет
  их потоком во временный файл в каталоге комнаты и переименовывает по завершении
  (без буферизации всего файла в памяти). Лимит одного файла — `SL_MAX_UPLOAD_MB`,
  рейт-лимит на IP — `SL_UPLOAD_PER_HOUR`, общая квота медиа комнаты —
  `SL_MAX_ROOM_MEDIA_MB`.

### Как клиент узнаёт сервер

1. Администратор публикует адрес сервера (`https://soundlink.example.com`) —
   только домен, без IP. DNS + TLS подтверждают подлинность.
2. В модалке создания комнаты пользователь вводит этот адрес; `GET /api/v1/info`
   проверяет, что это сервер SoundLink, и показывает имя/версию.
3. Ответ сервера содержит готовые `shareURL` и `hostToken` для созданной комнаты;
   invite-ссылки на комнаты всегда строятся от публичного `SL_BASE_URL`.

---

## 3. REST API (JSON, `Content-Type: application/json`)

Префикс `/api/v1`. Все методы, кроме `info`/`healthz` и invite-страниц `/r/`, `/s/`, `/j/`, требуют токен комнаты.

| Метод | Путь | Роль | Назначение |
|---|---|---|---|
| GET  | `/api/v1/info` | — | `{name, version, tls, instanceID, features[], limits:{maxUploadMB, maxTracks}}` |
| GET  | `/api/v1/link` | — | универсальная ссылка сервера: `{baseUrl, joinURL, kinds:["room","stream"], features[]}` |
| GET  | `/healthz` | — | проверка живости: запись в каталог данных (`503`, если недоступен), наличие `yt-dlp` и его версия (`checks.ytDlpVersion`) |
| POST | `/api/v1/rooms` | — | создать комнату: `{name, collaborative, tracks?, queue?, autoPlay?}` → `201 {room, shareURL, hostToken}` |
| GET  | `/api/v1/rooms/{id}` | любой токен | `{room, role, serverTime}` (room без полей доступа) |
| DELETE | `/api/v1/rooms/{id}` | host | удалить комнату (+файлы) |
| POST | `/api/v1/rooms/{id}/play` | ctl | `{trackID?, position?}` — играть трек (по умолчанию текущий) |
| POST | `/api/v1/rooms/{id}/pause` | ctl | пауза |
| POST | `/api/v1/rooms/{id}/resume` | ctl | снять с паузы |
| POST | `/api/v1/rooms/{id}/seek` | ctl | `{position: 42.5}` |
| POST | `/api/v1/rooms/{id}/next` | ctl | следующий трек |
| POST | `/api/v1/rooms/{id}/prev` | ctl | предыдущий (или в начало) |
| POST | `/api/v1/rooms/{id}/repeat` | ctl | `{enabled: bool}` |
| POST | `/api/v1/rooms/{id}/tracks/addURL` | ctl | `{url}` → **202 `{status:"accepted", state, queue}`**; сервер парсит источник в фоне (yt-dlp/probe/конфиг; при `SL_ALLOW_LOCAL_FILES=1` — ещё и путь на сервере), результат приходит всем слушателям по WebSocket (`queue`/`state`), ошибки — сообщением `error` с `code:"extract_failed"` |
| POST | `/api/v1/rooms/{id}/tracks/add` | ctl | `{tracks:[Track]}` — готовые треки (клиентский конфиг/плейлист) → `{added, state, queue}`; локальные `sourceURL` принимаются при `SL_ALLOW_LOCAL_FILES=1` только от хоста |
| DELETE | `/api/v1/rooms/{id}/tracks/{trackID}` | ctl | убрать трек из комнаты |
| POST | `/api/v1/rooms/{id}/queue/reorder` | ctl | `{queue:[trackID...]}` |
| POST | `/api/v1/rooms/{id}/upload?title=&artist=&duration=` | host | тело = сырые байты аудио (`application/octet-stream`) → `{track}`; файл пишется потоком, лимиты — `SL_MAX_UPLOAD_MB`, `SL_UPLOAD_PER_HOUR`, квота `SL_MAX_ROOM_MEDIA_MB` (`source=Upload`) |
| GET  | `/api/v1/rooms/{id}/ticket?trackID=` | любой токен | `{url, expiresIn, serverTime}` — подписанный билет на поток; `&fresh=1` сбрасывает закешированный CDN-URL (используется клиентом после `source_unavailable`) |
| GET  | `/stream/{id}/{trackID}?exp=&t=` | билет | аудио-прокси: Range-запросы, перемотка, 206/416; для HLS (в т.ч. `m3u8` из yt-dlp / YouTube Live) — переписанный плейлист. Ошибки источника типизированы: `503 upstream_not_ready` (+`Retry-After`) — повторить тот же URL, `502 source_unavailable` — нужен `fresh=1`; upstream-403 клиенту не отдаётся (403 зарезервирован за билетом) |
| GET  | `/stream/{id}/{trackID}/uri?u=&exp=&t=` | подпись | сегмент/ключ/вложенный плейлист HLS (подписывает сервер при перезаписи) |
| WS   | `/api/v1/rooms/{id}/ws` | любой токен | см. раздел 4; токен — `Authorization: Bearer`, `?token=` — запасной вариант для браузеров |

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
| GET | `/api/v1/streams/{id}/ticket` | любой токен | `{url, expiresIn, live, audio}` — билет на прослушивание; `audio` — есть ли свежие кадры (можно начинать сразу) |
| GET | `/stream/{id}/live?exp=&t=` | билет | непрерывный ADTS AAC поток (`audio/aac`) |
| WS | `/api/v1/streams/{id}/ingest` | host | бинарные кадры ADTS AAC от стримера; токен — `Authorization: Bearer` (`?token=` — для браузеров) |
| WS | `/api/v1/streams/{id}/ws` | любой токен | чат и статус эфира; токен — `Authorization: Bearer` (`?token=`) |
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
небольшой хвост (32 КБ) и ретранслирует кадры всем HTTP-слушателям без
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

**Прогрев источника.** Свежеподписанный URL YouTube CDN первые ~1–2 секунды
отвечает `403` и только потом начинает отдавать аудио. Поэтому после `yt-dlp`
сервер не публикует URL сразу, а зондирует его маленьким `Range: bytes=0-0`
запросом (backoff 0/0.3/0.7/1.2/2 с, бюджет 6 с) и кеширует только готовый.
На короткий `403` уже прогретого URL прокси сначала повторяет **тот же** URL
(0/0.3/0.8 с) и лишь затем перерезолвит источник; временные ошибки не попадают в
negative-cache. Текущий и следующий трек прогреваются в фоне при смене
воспроизведения.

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

Подключение: `wss://<host>/api/v1/rooms/{id}/ws` с заголовком
`Authorization: Bearer <токен>` (так делает клиент). Браузеры, которым заголовок
недоступен, могут передать `?token=<токен>`; reverse-proxy не пишет его в лог.
Сервер сразу шлёт `welcome` (полный снимок). Дальше — двунаправленный JSON по строкам:

**Сервер → клиент**

```jsonc
{"type":"welcome","role":"host","room":{...},"serverTime":1766812345678,"ticketTTL":900}
{"type":"ack","ref":"c-uuid","name":"seek","serverTime":1766812345700}
{"type":"state","playback":{...},"queue":["id",...],"queueRev":7,"serverTime":...,"listeners":3}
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
После применения команды отправитель получает `ack` с тем же `ref`, а всем
участникам (включая отправителя) уходит `state` (или `queue`, если изменилась
очередь) уже без `ref` — остальные обновляются тем же сообщением.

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
- **Выгрузка по LRU.** Число одновременно загруженных в память комнат ограничено
  `SL_MAX_ROOMS` (по умолчанию 500). При переполнении выгружается самая давно
  использованная комната; её состояние уже лежит на диске, поэтому выгрузка
  прозрачна — следующее обращение снова поднимает комнату.
- **Архитектура — single-node.** Состояние комнат живёт в памяти инстанса, на
  диск (`data/rooms/<id>.json`, загруженные файлы в `data/`) пишется
  персистентная копия. Распределённых блокировок, общего реестра комнат и
  межпроцессной синхронизации WebSocket нет, поэтому:
  - несколько инстансов за одним балансировщиком **не** делят комнату: у каждого
    своя копия состояния и свой WS-хаб, и запросы одной комнаты нельзя размазывать
    между ними;
  - общий том `data/` между инстансами небезопасен: два процесса могут писать
    один и тот же файл комнаты и затирать изменения друг друга;
  - практичный вариант масштабирования — независимые инстансы под разные домены
    или непересекающиеся группы комнат (конфиг — только env).
- **Парсинг.** `yt-dlp -J -f bestaudio/best --no-playlist` для одиночных ссылок и
  `-J` (до `SL_MAX_PLAYLIST` треков) для плейлистов; VK Музыка парсится нативно
  (`audio.getById` / `audio.getPlaylistById` через анонимный токен веб-клиента, как
  в приложении); прямые ссылки проверяются
  HEAD/GET-пробом по `Content-Type`/расширению; `.link`-конфиги и JSON читаются
  напрямую. При `SL_ALLOW_LOCAL_FILES=1` локальные пути проверяются по диску
  сервера (файл обязан существовать и быть аудио) и принимаются от хоста комнаты.
  Результат кешируется в памяти на 20 мин; после резолва URL прогревается (см.
  выше), а на временный `403` сначала повторяется тот же URL. Локальные
  файлы физически лежат на конкретном инстансе — другой инстанс видит их, только
  если у него смонтирован тот же каталог с музыкой.

## 6. Конфигурация (env)

| Переменная | По умолчанию | Значение |
|---|---|---|
| `SL_ADDR` | `:8090` | listen-адрес HTTP |
| `SL_BASE_URL` | из Host-заголовка | публичный базовый URL для share-ссылок |
| `SL_DATA_DIR` | `./data` | комнаты, загрузки, secret |
| `SL_INSTANCE_ID` | `hostname` | идентификатор инстанса |
| `SL_IDLE_TTL` | `10m` | таймаут сна комнаты |
| `SL_TICKET_TTL` | `15m` | базовый срок билета на поток; под длинный трек продлевается автоматически |
| `SL_TLS_MODE` | `off` | `off` \| `acme` \| `file` |
| `SL_ACME_DOMAINS` / `SL_ACME_EMAIL` | — | домены и e-mail для Let's Encrypt |
| `SL_TLS_CERT` / `SL_TLS_KEY` | — | файлы сертификата в режиме `file` |
| `SL_HTTPS_ADDR` | `:443` | адрес TLS-листа (для HTTP-01 нужен доступ с :80) |
| `SL_YTDLP_PATH` | `yt-dlp` (ищем в PATH) | путь к бинарнику |
| `SL_VK_LOGIN_BASE` / `SL_VK_API_BASE` | — | подмена адресов VK для mock-сервера (тесты) |
| `SL_MAX_PLAYLIST` | `300` | лимит треков из плейлиста |
| `SL_MAX_TRACKS` | `1000` | лимит треков в комнате |
| `SL_MAX_UPLOAD_MB` | `100` | лимит одного загружаемого файла |
| `SL_UPLOAD_PER_HOUR` | `60` | рейт-лимит загрузок файлов с IP |
| `SL_MAX_ROOM_MEDIA_MB` | `512` | квота медиа (загруженных файлов) на комнату, МБ |
| `SL_MAX_ROOMS` | `500` | максимум комнат в памяти; лишние выгружаются по LRU |
| `SL_CREATE_PER_HOUR` | `12` | рейт-лимит создания комнат с IP |
| `SL_EXTRACT_PER_MINUTE` | `30` | рейт-лимит парсинга с IP |
| `SL_CORS_ORIGIN` | `*` | `Access-Control-Allow-Origin` для API |
| `SL_TRUSTED_PROXIES` | пусто | CSV CIDR/IP прокси, от которых принимаются `X-Forwarded-For`/`X-Forwarded-Host`; пусто — заголовки игнорируются |
| `SL_ALLOW_PRIVATE_SOURCES` | `false` | разрешить исходящие соединения к private/loopback/link-local адресам (локальная разработка, smoke) |
| `SL_LOG_REQUESTS` | `off` | access-лог запросов без query-строки |
| `SL_ALLOW_LOCAL_FILES` | `false` | разрешить хостам комнат читать аудио с диска сервера (только локальная/доверенная установка) |

## 7. Запуск и деплой

### Разработка (macOS/Linux)

```bash
cd Server
Scripts/build.sh              # → bin/soundlink-server, авто (хост); 2-й аргумент — arm64|amd64
Scripts/run.sh                # http://127.0.0.1:8090, TLS off
SL_ALLOW_LOCAL_FILES=1 Scripts/run.sh          # + локальные файлы на сервере
SL_ALLOW_PRIVATE_SOURCES=1 Scripts/run.sh      # + источники на 127.0.0.1/private (smoke)
```

Требования: Go 1.27+, `yt-dlp` в PATH для внешних сайтов (VK Музыка, прямые ссылки
и конфиги работают без него).

### Прод, одной командой (Docker + Caddy = автоматический HTTPS)

```bash
cd Server/deploy
./deploy.sh soundlink.example.com admin@example.com
```

Скрипт создаёт `.env`, собирает образ и поднимает **оба** сервиса
(`docker compose up -d --build`): Go-сервер и Caddy с Let's Encrypt. Затем он ждёт
healthcheck сервера (до 3 минут) и печатает итоговые адреса. На хосте должны быть
свободны порты **80/443**; Caddy публикует их, а сервер слушает `:8090` только
внутри compose-сети. Caddy запускается после того, как сервер стал `healthy`
(`depends_on: condition: service_healthy`).

Сервер доступен по `https://soundlink.example.com`, в контейнере TLS off —
терминацию делает Caddy. Логи: `docker compose logs -f`.

`SL_TRUSTED_PROXIES` в `docker-compose.yml` по умолчанию — `172.16.0.0/12`
(сеть compose): только Caddy может задавать `X-Forwarded-*`. Если перед Caddy
стоит ещё один балансировщик/CDN, добавьте его CIDR в эту переменную.

Образ создаёт `/data` с владельцем `soundlink` (uid 10001), поэтому новый том
сразу доступен на запись. Если том `soundlink-data` остался от старой версии
образа и принадлежит root, один раз исправьте владельца:

```bash
docker compose run --rm --user root --entrypoint chown server -R 10001:10001 /data
```

Ручной TLS на самом сервере (без Caddy). Для ACME нужен порт 80 (HTTP-01 и
редирект на HTTPS), поэтому `SL_ADDR` переопределяется на `:80`:

```bash
docker run -d --name soundlink-server -p 80:80 -p 443:443 \
  -v soundlink-data:/data -e SL_TLS_MODE=acme -e SL_ADDR=:80 \
  -e SL_ACME_DOMAINS=soundlink.example.com -e SL_ACME_EMAIL=admin@example.com \
  soundlink/server:latest
```

(`SL_HTTPS_ADDR` по умолчанию `:443`; если меняете — публикуйте соответствующий порт.)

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

Скрипт smoke-теста сам поднимает локальный `python3 -m http.server` —
для источника на `127.0.0.1` сервер должен быть запущен с
`SL_ALLOW_PRIVATE_SOURCES=1` (иначе addURL вернёт 400/502, и скрипт подскажет это).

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

Тесты: `go test ./...` (`make test-race` — с race detector; права, транспорт,
парсеры, билеты, e2e-стриминг на httptest).
