# План доработок SoundLink (декабрь 2026)

ТЗ составлено по итогам общего ревью. Документ — источник истины для всех исполнителей:
протокольные контракты фиксированы здесь, имплементация обязана им следовать.

Обозначения: **[S]** сервер (Go), **[M]** macOS-клиент (Swift), **[W]** Windows-клиент (Rust),
**[D]** документация. Запрещено коммитить; изменения оставляются в рабочем дереве.
Запрещено трогать незакоммиченные пользовательские правки в файлах
`MacOS/Sources/SoundLink/UI/ContentView.swift`, `PlayerBar.swift`, `RoomView.swift`, `TrackRow.swift`.

---

## 1. Мотивация (что нашло ревью)

1. **SSRF-лазейка yt-dlp**: все Go-fetch'ы идут через netguard-dialer, но yt-dlp — отдельный
   процесс и резолвит DNS сам → DNS-rebinding в обход SSRF-политики.
2. **Чат трансляций без защит**: нет лимита длины/частоты сообщений, нет лимита на число
   пользователей и слушателей, запись на диск на каждое сообщение под глобальным `saveMu`.
3. **Graceful shutdown неполный**: TLS/redirect-листенеры в режимах `file`/`acme` не останавливаются.
4. **Rate limiter без потолка памяти**; GC карты раз в 10 периодов.
5. **Broadcast-шторм**: каждая мутация комнаты рассылает полный снапшот (до ~65 КБ на клиента);
   серия быстрых мутаций = пачка идентичных рассылок.
6. **Короткий grace инджеста** (15 с) — обрыв на мобильной сети убивает эфир.
7. **[M]** отсутствие реакции на stall/buffer-empty AVPlayer; безлимитные переподключения
   live-слушателя (плоские 1.8 с) и инджеста; тихая потеря `library.json` без бэкапа;
   `try?`-проглатывание ошибок сохранения; утечка `pingTask`.
8. **[W]** аудио эфира идёт через UI-поток; AAC-энкодер внутри cpal-колбэка; неконтролируемый
   room-outbox; линейный ресемплер без антиалиасинга; блокирующий HTTP в `on_exit`; мёртвый код.
9. **[W]** нет CI.
10. **[D]** README root называет Windows «заготовкой»; документация отстаёт от кода.

---

## 2. Контракт чата живых трансляций (общий для S/M/W)

### 2.1 Серверные правила

Транспорт: WS `/api/v1/streams/{id}/ws` (`{"type":"chat","text":…}`) и REST
`POST /api/v1/streams/{id}/chat` (`{text}`) — **одна и та же политика**.

| Правило | Поведение при нарушении |
|---|---|
| Размер: `text` после санитизации > `SL_CHAT_MAX_RUNES` (1000) или сырое тело > 4 КБ | ошибка, соединение НЕ закрывается: WS `{"type":"error","code":"chat_too_long","message":…}`; REST `400 chat_too_long`. Пустой текст → как сейчас (`bad_request`). |
| Частота: token bucket на **идентичность** (хеш юзер-токена; гость — по IP стрима). Ёмкость `SL_CHAT_BURST` (20), пополнение **1 токен/с** | `{"type":"error","code":"rate_limited","retryAfter":<мс до следующего токена>}`; REST `429` + заголовок `Retry-After` (с). 20 быстрых сообщений проходят молча, 21-е — polite-ошибка. |
| Бан-политика: ≥ **5 отказов `rate_limited` за 15 с** (константы в коде) = спам | сервер шлёт `{"type":"error","code":"chat_kicked","message":"Временный бан за спам"}`, закрывает WS кодом **1008**, reason `chat_spam`; идентичность замолчала на `SL_CHAT_MUTE` (60 с). Во время мута подключение чата возможно, но сообщения отвергаются `{"type":"error","code":"chat_muted","retryAfter":…}` (REST `403 chat_muted`). **Аудио и прослушивание не затрагиваются.** |
| Логин: > 5 попыток/мин на IP по стриму | `429 rate_limited`. |
| Емкость: пользователей больше `SL_MAX_STREAM_USERS` (1000) | `507 stream_full` (WS — error `stream_full`). |
| Слушателей live больше `SL_MAX_LIVE_LISTENERS` (2000; 0 = безлимит) | `GET /stream/{id}/live` → `503 listeners_full` + `Retry-After: 10`. |

Прочее:
- `sanitizeChat`: управляющие символы вырезаются (как сейчас), **тихий truncate убран** —
  слишком длинное сообщение отвергается (`chat_too_long`), лимит 1000 рун.
- Медленный чат-клиент (переполнен send-буфер) — закрывать, как в room-hub, а не дропать.
- История чата (300 сообщений) — без изменений.

### 2.2 Клиентское поведение (одинаковое на M и W)

- Поле ввода: хард-лимит **1000** символов (счётчик при приближении к лимиту).
- `chat_too_long` / `rate_limited`: сообщение под полем ввода (текст ошибки / «попробуйте через
  N c»), кнопка отправки блокируется до истечения `retryAfter` (клиентский cooldown = серверный + 0.5 с).
- `chat_muted`: баннер «вы не можете писать в чат N c» с обратным отсчётом.
- `chat_kicked` / закрытие кодом 1008 (`chat_spam`): **автопереподключение чата не выполняется**
  (в отличие от обрывов сети), баннер «временно отключены за спам», кнопка ручного reconnect.
  Разрывы по сети продолжают переподключаться по существующей политике.

### 2.3 Конфиг (добавлены в `internal/config` фундаментом, не переопределять)

```
SL_CHAT_MAX_RUNES=1000        SL_CHAT_BURST=20            SL_CHAT_MUTE=60s
SL_MAX_STREAM_USERS=1000      SL_MAX_LIVE_LISTENERS=2000  SL_CHAT_SAVE_DEBOUNCE=2s
SL_STREAM_GRACE=45s           SL_BROADCAST_COALESCE=120ms SL_SHUTDOWN_TIMEOUT=10s
SL_YTDLP_PROXY=true           SL_LOGIN_PER_MINUTE=5
```

---

## 3. Рабочие пакеты

### P1. Сервер: чат и лимиты трансляций **[S]** — файлы: `internal/stream/*`, `internal/server/stream_chat.go`, `internal/server/stream_api.go`, `internal/server/stream_live.go`, тесты там же

- Реализовать §2 полностью (token bucket со стриками — общий helper для WS и REST;
  муты по хешу идентичности с TTL и чисткой).
- Grace инджеста: `scheduleStreamCleanup` использует `cfg.StreamGrace` (45 с) вместо 15 с.
- Персистентность чата: сохранить в `stream.Manager` коалесирование записи (pattern из
  `room/manager.go`: dirty+timer, flush при stop/delete/shutdown, `Stop/FlushAll` в менеджере),
  `saveMu` больше не держится на каждое сообщение; уникальный temp-файл при записи.
- `handleLive`: проверка `MaxLiveListeners` до subscribe.
- Тесты: burst 20 проходит/21 нет; 5×rate_limited за 15с → 1008 и mute; mute спадает;
  guests-по-IP; REST-эквивалентность; users cap; login rate; listeners cap; debounce сохраняет.

### P2. Сервер: netguard-прокси для yt-dlp **[S]** — файлы: `internal/netguard/proxy.go` (новый), `internal/netguard/netguard.go` (рефактор резолва наружу), `internal/extract/extract.go`, `internal/server/server.go` (только `New()`), тесты

- `netguard.StartGuardProxy(allowPrivate bool) (*GuardProxy, error)` — HTTP-прокси на
  `127.0.0.1:0`: absolute-URI (http) форвардится через `netguard.New(allowPrivate)` клиент;
  CONNECT — guarded-резолв имени (`IsPublicIP`), dial на конкретный public IP, двусторонний pump.
  Никаких приватных адресов, кроме случая `allowPrivate`. Закрытие — `Close()`.
- `extract.Extractor`: поле `Proxy string`; `runYtdlp` добавляет `--proxy http://127.0.0.1:PORT`
  при непустом `Proxy`; `--no-playlist` и существующие флаги не меняются.
- `server.New`: при `cfg.YtdlpProxy && ex.HasTool()` поднять GuardProxy и `ex.SetProxy(...)`,
  `log.Printf` о режиме; при `AllowPrivateSources` прокси не-guarded (или не поднимать —
  зафиксировать выбор в комментарии).
- Тесты: http-форвардинг, CONNECT-туннель (TLS-echo на loopback через allowPrivate-прокси),
  guarded-режим отверкает CONNECT к loopback.

### P3. Сервер: shutdown, rate limiter, коалесинг broadcast **[S]** — файлы: `cmd/server/main.go`, `internal/server/server.go`, `internal/server/ws.go`

- main.go: держать все запущенные `*http.Server` (main, tls, redirect); по сигналу —
  `Shutdown(SL_SHUTDOWN_TIMEOUT)` каждого, затем `ShutdownStreams`, `mgr.Stop()`.
- `rateLimiter`: жёсткий потолок 100 000 ключей; GC раз в `period` (не 10×); при переполнении
  вытеснять протухшие, затем старые 25% по `window`.
- ws hub: коалесинг рассылок `state`/`queue` на комнату в окне `SL_BROADCAST_COALESCE`
  (первое событие — немедленно, последующие в окне схлопываются в самые свежие; `queue`
  перед `state`; presence не коалесится). Контракт очереди сообщений клиенту не меняется
  (`queueRev` монотонна). В prewarm-хуках ничего не терять (`prewarmPlayback` запускать на
  каждое фактическое событие, не на каждое сообщение клиента — допустимо на схлопнутое).
- Тесты: коалесинг (2 быстрые мутации → ≤2 state-сообщения, rev актуальный), лимитер
  (cap, evict), shutdown smoke (httptest — только рефакторинг жизненного цикла).

### P4. macOS-клиент **[M]** — `Services/AudioPlayer.swift`, `Rooms/RoomsStore.swift`, `Streams/*`, `Services/LibraryPersistence.swift`, `Services/LibraryStore.swift`, UI чата (кроме запрещённых 4 файлов), `MacOS/Tests`

- **Stall-обработка**: наблюдения `AVPlayerItemPlaybackStalled`, `isPlaybackBufferEmpty`,
  `isPlaybackLikelyToKeepUp`; состояние `isStalling`; `RoomsStore.reconcile` не шлёт seek
  во время stall; после разрешения — одна перемотка к серверной позиции. UI показывает
  буферизацию (существующий индикатор).
- **Backoff** live-слушателя и инджеста: экспоненциальный 1.5→30 с + jitter, бюджет
  (слушатель — как комнаты 6/120 с; инджест — пока панель открыта, но с тем же ростом
  интервала). Чистая функция политики (pattern `RoomRetryPolicyTests`) + юнит-тесты.
- **Библиотека**: перед перезаписью `library.json` — atomic rename предыдущего в
  `library.json.bak`; при декод-ошибке повреждённый файл переносится в
  `library.json.corrupt-<timestamp>` и НЕ затирается спасом; ошибки записи логируются
  (os_log) + флаг состояния стора (без crash-поведения).
- `pingTask`: выход цикла при `nil self`; `saveQueue.sync` при termination — barrier-async
  + semaphore-wait с таймаутом 2 с.
- `createRoom`: частичные ошибки загрузки — агрегировать и показать предупреждение.
- **Чат (UI+сеть)**: см. §2.2. Лимит поля 1000; обработка `chat_too_long`/`rate_limited`
  (cooldown по `retryAfter`)/`chat_muted` (баннер со счётчиком)/`chat_kicked`/close 1008
  (без авто-reconnect, ручной кнопкой).
- `swift build` + `swift test` зелёные; новые тесты добавить в `MacOS/Tests/SoundLinkTests`
  (CI их подхватит сам).

### P5. Windows-клиент **[W]** — `services/capture.rs`, `services/player.rs`, `streams.rs`, `app/stream_impl.rs`, `rooms.rs`, `app/mod.rs`, `util.rs`, тесты

- **Пайплайн эфира**: cpal-колбэк только пишет PCM в SPSC-кольцо (без локов аллокаций);
  отдельная encode-тред читает кольцо, ресемплит, кодирует ADTS, кладёт в существующую
  bounded-очередь инджеста (512) с учётом дропов. UI-поток больше не переносит аудио
  (`Event::Capture` оставить только для индикатора уровня, throttle ≤20 Гц, или удалить).
- Room WS outbox → bounded (256) с politikой: переполнение → разрыв и reconnect по политике.
- **Ресемплер**: антиалиасинг (окно-sinc или linear+MovingAverage-LP до понижения) в
  `util.rs`, общий для playback/capture; юнит-тест: тон 0.45·Nyquist источника при
  даунсемпле подавлен ≥60 дБ, полезный диапазон ≤0.2·Nyquist не тронут (±0.5 дБ).
- `on_exit`: DELETE/stop — detached background task, UI не блокирует.
- Убрать мёртвый `last_seek_check`; drain-worker: атомарный stop-флаг вместо busy-wait.
- **Чат**: §2.2 (лимит поля 1000, cooldown, баннеры, запрет авто-reconnect при 1008).
- `cargo fmt`; `cargo test` (native-часть) зелёные; `cargo check --target x86_64-pc-windows-msvc`
  где возможно локально.

### P6. CI **[CI]** — `.github/workflows/ci.yml`

- Job `windows`: `windows-latest`, `Swatinem/rust-cache`, `cargo fmt --check`,
  `cargo test --manifest-path Windows/Cargo.toml` (без GUI-запуска).

### P7. Документация и уборка **[D]** — после P1–P6

- README.md (root): Windows — полноценный клиент; ссылки обновить.
- Server/README.md: новые env (таблица), политика чата (§2), yt-dlp через guard-прокси,
  graceful shutdown, коалесинг broadcast, grace 45 с.
- docs/architecture.md: разделы про чат-защиту, guard-прокси, коалесинг; «осознанные
  компромиссы» обновить.
- MacOS/README.md, Windows/README.md: новые поведения клиента (stall, backoff, chat UX,
  .bak библиотеки).
- Уборка: `Windows/target/` (~6.4 ГБ, `cargo clean`), устаревшие артефакты `Windows/dist`,
  `Server/bin` (старый бинарь), `MacOS/dist` (устаревшие сборки), `.DS_Store`, временные
  файлы в `Server/data` (`*.tmp`, сиротские `.upload`); пользовательский `Server/data`
  (комнаты, секрет) НЕ трогать.

---

## 4. Порядок выполнения

| Волна | Пакеты | Комментарий |
|---|---|---|
| 0 | фундамент: конфиг-ножки (§2.3) в `internal/config` — делает оператор | один агент не трогает config.go |
| 1 | P1 ∥ P2 ∥ P4 ∥ P5 | непересекающиеся файлы внутри волн |
| 2 | P3 ∥ P6 | P3 идёт после P1/P2 (общий `server.go`) |
| 3 | приёмка оператором: `go test -race ./...`, `swift test`, `cargo test` | фиксы точечно |
| 4 | P7 | после стабилизации кода |

## 5. Критерии приёмки

1. `go vet`, `gofmt`, `go test -race ./...` — зелёные; новые тесты на каждое правило §2.
2. `swift build && swift test` — зелёные; чистые backoff-тесты.
3. `cargo fmt --check` и `cargo test` (native) — зелёные.
4. Ни один клиент не рвет аудио при спаме-бане (только чат); при kick нет автопереподключения чата.
5. yt-dlp запускается с `--proxy` на loopback-guard; CONNECT к приватным сетям отвергается
   (тест).
6. README/архитектура соответствуют коду; мусорные сборки удалены.
