package extract

// Native VK Music client. It mirrors the desktop app's VKMusic.swift: public
// VK tracks and playlists are parsed without user credentials through an
// anonymous visitor token, so a room link like
// `https://vk.com/audio-2001_456239017` works exactly like in the local
// library instead of depending on yt-dlp (which has no VK audio extractor).
// Signed stream URLs are IP-bound and expire quickly, so only the canonical
// track link is stored in the room; the stream is resolved right before the
// proxy fetches it.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	"soundlink/server/internal/model"
	"soundlink/server/internal/room"
)

const (
	vkClientID   = "6287487"
	vkAPIVersion = "5.282"
	vkUserAgent  = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:153.0) Gecko/20100101 Firefox/153.0"
	// How long a resolved VK stream URL is reused by the proxy cache.
	vkStreamTTL = 20 * time.Minute
)

// Public client secrets of VK's web client, used only to request an anonymous
// visitor token. Both are tried so a VK-side rotation of one does not break
// parsing immediately.
var vkAnonymSecrets = []string{"QbYic1K3lEV5kTGiqlq2", "o557NLIkAErNhakXrQ7A"}

type vkLoginSeed struct{ base, origin string }

var vkLoginSeeds = []vkLoginSeed{
	{"https://login.vk.ru", "https://vk.ru"},
	{"https://login.vk.com", "https://vk.com"},
}

var vkAPIBaseSeeds = []string{
	"https://web.api.vk.ru/method",
	"https://web.api.vk.com/method",
	"https://api.vk.ru/method",
	"https://api.vk.com/method",
}

// vkClient is safe for concurrent use.
type vkClient struct {
	http       *http.Client
	loginSeeds []vkLoginSeed
	apiBases   []string

	mu     sync.Mutex
	token  string
	expiry time.Time
}

func newVKClient() *vkClient {
	c := &vkClient{
		http:       &http.Client{Timeout: 25 * time.Second},
		loginSeeds: vkLoginSeeds,
		apiBases:   vkAPIBaseSeeds,
	}
	if override := strings.TrimSpace(os.Getenv("SL_VK_LOGIN_BASE")); override != "" {
		trimmed := strings.TrimRight(override, "/")
		origin := trimmed
		if u, err := url.Parse(trimmed); err == nil && u.Scheme != "" && u.Host != "" {
			origin = u.Scheme + "://" + u.Host
		}
		c.loginSeeds = []vkLoginSeed{{trimmed, origin}}
	}
	if override := strings.TrimSpace(os.Getenv("SL_VK_API_BASE")); override != "" {
		c.apiBases = []string{override}
	}
	return c
}

// ------------------------------------------------------------------- links ---

type vkTrackID struct {
	ownerID   int64
	audioID   int64
	accessKey string
}

// apiParam is the `audios` value expected by audio.getById.
func (id vkTrackID) apiParam() string {
	value := fmt.Sprintf("%d_%d", id.ownerID, id.audioID)
	if id.accessKey != "" {
		value += "_" + id.accessKey
	}
	return value
}

// sourceURL is the canonical link stored in the room (never a signed URL).
func (id vkTrackID) sourceURL() string {
	value := fmt.Sprintf("https://vk.com/audio%d_%d", id.ownerID, id.audioID)
	if id.accessKey != "" {
		value += "_" + id.accessKey
	}
	return value
}

type vkLink struct {
	track       *vkTrackID
	ownerID     int64
	playlistID  int64
	playlistKey string
	isPlaylist  bool
}

var (
	vkTrackPathRe    = regexp.MustCompile(`(?i)^/audio(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?/?$`)
	vkTrackZRe       = regexp.MustCompile(`(?i)^audio_?(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?$`)
	vkPlaylistPathRe = regexp.MustCompile(`(?i)^/(?:music/)?(?:playlist|album)/(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?/?$`)
	vkPlaylistZRe    = regexp.MustCompile(`(?i)^audio_playlist(-?\d+)_(\d+)(?:(?:_|/)([A-Za-z0-9]+))?`)
)

func isVKHost(host string) bool {
	h := strings.ToLower(host)
	for _, base := range []string{"vk.com", "vk.ru", "vkontakte.ru"} {
		if h == base || strings.HasSuffix(h, "."+base) {
			return true
		}
	}
	return false
}

// parseVKLink recognizes track and playlist links (vk.com / vk.ru /
// vkontakte.ru, including legacy `?z=audio…` share links).
func parseVKLink(u *url.URL) (vkLink, bool) {
	if u == nil || !isVKHost(u.Host) {
		return vkLink{}, false
	}
	query := u.Query()
	z := ""
	for key := range query {
		if strings.EqualFold(key, "z") {
			z = query.Get(key)
		}
	}
	if groups := vkTrackPathRe.FindStringSubmatch(u.Path); groups != nil {
		if owner, audio, ok := vkIDs(groups); ok {
			return vkLink{track: &vkTrackID{ownerID: owner, audioID: audio, accessKey: cleanKey(groups[3])}}, true
		}
	}
	if groups := vkTrackZRe.FindStringSubmatch(z); groups != nil {
		if owner, audio, ok := vkIDs(groups); ok {
			return vkLink{track: &vkTrackID{ownerID: owner, audioID: audio, accessKey: cleanKey(groups[3])}}, true
		}
	}
	queryKey := ""
	for key := range query {
		if strings.EqualFold(key, "access_key") || strings.EqualFold(key, "access_hash") {
			queryKey = query.Get(key)
		}
	}
	if groups := vkPlaylistPathRe.FindStringSubmatch(u.Path); groups != nil {
		if owner, playlist, ok := vkIDs(groups); ok {
			key := firstNonEmptyString(queryKey, cleanKey(groups[3]))
			return vkLink{ownerID: owner, playlistID: playlist, playlistKey: key, isPlaylist: true}, true
		}
	}
	if groups := vkPlaylistZRe.FindStringSubmatch(z); groups != nil {
		if owner, playlist, ok := vkIDs(groups); ok {
			key := firstNonEmptyString(queryKey, cleanKey(groups[3]))
			return vkLink{ownerID: owner, playlistID: playlist, playlistKey: key, isPlaylist: true}, true
		}
	}
	return vkLink{}, false
}

func vkIDs(groups []string) (int64, int64, bool) {
	if len(groups) < 3 {
		return 0, 0, false
	}
	owner, err1 := strconv.ParseInt(groups[1], 10, 64)
	id, err2 := strconv.ParseInt(groups[2], 10, 64)
	if err1 != nil || err2 != nil {
		return 0, 0, false
	}
	return owner, id, true
}

func cleanKey(raw string) string {
	return strings.TrimSpace(raw)
}

func firstNonEmptyString(values ...string) string {
	for _, v := range values {
		if v = strings.TrimSpace(v); v != "" {
			return v
		}
	}
	return ""
}

// ------------------------------------------------------------ anonymous auth ---

func (v *vkClient) ensureToken(ctx context.Context) (string, error) {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.token != "" && time.Until(v.expiry) > 2*time.Minute {
		return v.token, nil
	}
	token, expiry, err := v.fetchToken(ctx)
	if err != nil {
		return "", err
	}
	v.token, v.expiry = token, expiry
	return token, nil
}

func (v *vkClient) invalidateToken() {
	v.mu.Lock()
	v.token, v.expiry = "", time.Time{}
	v.mu.Unlock()
}

func (v *vkClient) fetchToken(ctx context.Context) (string, time.Time, error) {
	lastErr := errors.New("VK недоступен")
	for _, host := range v.loginSeeds {
		for _, secret := range vkAnonymSecrets {
			token, expiry, err := v.requestToken(ctx, host, secret)
			if err != nil {
				lastErr = err
				if ctx.Err() != nil {
					return "", time.Time{}, ctx.Err()
				}
				continue
			}
			return token, expiry, nil
		}
	}
	return "", time.Time{}, lastErr
}

func (v *vkClient) requestToken(ctx context.Context, host vkLoginSeed, secret string) (string, time.Time, error) {
	form := url.Values{}
	form.Set("client_id", vkClientID)
	form.Set("app_id", vkClientID)
	form.Set("client_secret", secret)
	form.Set("scopes", "audio_anonymous,video_anonymous,photos_anonymous,profile_anonymous")
	form.Set("isApiOauthAnonymEnabled", "false")
	form.Set("version", "1")

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, host.base+"/?act=get_anonym_token", strings.NewReader(form.Encode()))
	if err != nil {
		return "", time.Time{}, err
	}
	req.Header.Set("User-Agent", vkUserAgent)
	req.Header.Set("Accept", "*/*")
	req.Header.Set("X-Requested-With", "XMLHttpRequest")
	req.Header.Set("Origin", host.origin)
	req.Header.Set("Referer", host.origin+"/")
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")

	resp, err := v.http.Do(req)
	if err != nil {
		return "", time.Time{}, err
	}
	defer resp.Body.Close()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", time.Time{}, fmt.Errorf("VK token HTTP %d", resp.StatusCode)
	}
	var obj map[string]any
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&obj); err != nil {
		return "", time.Time{}, fmt.Errorf("VK token: некорректный ответ")
	}
	kind := strings.ToLower(vkString(obj["type"]))
	if kind != "okay" && kind != "ok" {
		return "", time.Time{}, fmt.Errorf("VK token: %s", firstNonEmptyString(vkString(obj["error_info"]), vkString(obj["error"]), "неизвестная ошибка"))
	}
	data, _ := obj["data"].(map[string]any)
	token := strings.TrimSpace(vkString(data["access_token"]))
	if token == "" {
		return "", time.Time{}, errors.New("VK token: пустой токен")
	}
	expiry := time.Now().Add(6 * time.Hour)
	if raw, ok := vkFloat(data["expires"]); ok && raw > 0 {
		expiry = time.Unix(int64(raw), 0)
	}
	return token, expiry, nil
}

// ------------------------------------------------------------------ API ---

type vkAPIError struct {
	code    int
	message string
}

func (e *vkAPIError) Error() string {
	return fmt.Sprintf("VK API %d: %s", e.code, e.message)
}

func (v *vkClient) call(ctx context.Context, method string, params map[string]string) (any, error) {
	token, err := v.ensureToken(ctx)
	if err != nil {
		return nil, err
	}
	refreshed := false
	for {
		response, apiErr, transportErr := v.request(ctx, method, params, token)
		if transportErr != nil {
			return nil, transportErr
		}
		if apiErr == nil {
			return response, nil
		}
		if apiErr.code == 5 && !refreshed {
			refreshed = true
			v.invalidateToken()
			if token, err = v.ensureToken(ctx); err != nil {
				return nil, err
			}
			continue
		}
		return nil, apiErr
	}
}

func (v *vkClient) request(ctx context.Context, method string, params map[string]string, token string) (any, *vkAPIError, error) {
	lastErr := errors.New("VK API недоступен")
	for _, base := range v.apiBases {
		endpoint, err := url.Parse(strings.TrimRight(base, "/") + "/" + method)
		if err != nil {
			continue
		}
		query := endpoint.Query()
		query.Set("access_token", token)
		query.Set("client_id", vkClientID)
		query.Set("v", vkAPIVersion)
		for key, value := range params {
			query.Set(key, value)
		}
		endpoint.RawQuery = query.Encode()

		req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint.String(), nil)
		if err != nil {
			lastErr = err
			continue
		}
		req.Header.Set("User-Agent", vkUserAgent)
		req.Header.Set("Accept", "*/*")

		resp, err := v.http.Do(req)
		if err != nil {
			if ctx.Err() != nil {
				return nil, nil, ctx.Err()
			}
			lastErr = err
			continue
		}
		var obj map[string]any
		decodeErr := json.NewDecoder(io.LimitReader(resp.Body, 16<<20)).Decode(&obj)
		resp.Body.Close()
		if resp.StatusCode < 200 || resp.StatusCode >= 300 {
			lastErr = fmt.Errorf("VK API HTTP %d", resp.StatusCode)
			continue
		}
		if decodeErr != nil {
			lastErr = errors.New("VK API: некорректный ответ")
			continue
		}
		if raw, ok := obj["error"].(map[string]any); ok {
			code, _ := vkInt64(raw["error_code"])
			return nil, &vkAPIError{code: int(code), message: vkString(raw["error_msg"])}, nil
		}
		return obj["response"], nil, nil
	}
	return nil, nil, lastErr
}

// ---------------------------------------------------------------- extract ---

func (e *Extractor) vkClient() *vkClient {
	if e.VK == nil {
		e.VK = newVKClient()
	}
	return e.VK
}

func (e *Extractor) extractVK(ctx context.Context, link vkLink) (*Result, error) {
	if link.isPlaylist {
		return e.vkPlaylist(ctx, link)
	}
	if link.track == nil {
		return nil, ErrInvalidURL
	}
	audio, err := vkAudioByID(ctx, e.vkClient(), link.track.apiParam())
	if err != nil {
		return nil, vkFailure(err)
	}
	tr, rawURL, ok := vkTrackFromAudio(audio, link.track.accessKey)
	if !ok {
		return nil, fmt.Errorf("%w: VK не вернул трек (удалён, скрыт или нужен вход)", ErrNothingFound)
	}
	res := &Result{Tracks: []model.Track{tr}, Streams: map[string]room.ResolvedStream{}}
	if stream := vkStream(rawURL); stream != nil {
		res.Streams[tr.ID] = *stream
	}
	return res, nil
}

func (e *Extractor) vkPlaylist(ctx context.Context, link vkLink) (*Result, error) {
	params := map[string]string{
		"owner_id":     strconv.FormatInt(link.ownerID, 10),
		"playlist_id":  strconv.FormatInt(link.playlistID, 10),
		"extra_fields": "audio_ids",
	}
	if link.playlistKey != "" {
		params["access_key"] = link.playlistKey
	}
	response, err := e.vkClient().call(ctx, "audio.getPlaylistById", params)
	if err != nil {
		return nil, vkFailure(err)
	}

	var root map[string]any
	switch value := response.(type) {
	case map[string]any:
		root = value
	case []any:
		for _, item := range value {
			if m, ok := item.(map[string]any); ok {
				root = m
				break
			}
		}
	}
	if root == nil {
		return nil, fmt.Errorf("%w: плейлист VK пуст или недоступен", ErrNothingFound)
	}
	playlist, _ := root["playlist"].(map[string]any)
	if playlist == nil {
		playlist = root
	}
	name := strings.TrimSpace(vkString(playlist["title"]))

	var tracks []model.Track
	seen := map[string]bool{}
	var keys map[string]string
	appendAudio := func(item map[string]any) {
		fallback := ""
		if keys != nil {
			owner, _ := vkInt64(item["owner_id"])
			audio, _ := vkInt64(item["id"])
			fallback = keys[fmt.Sprintf("%d_%d", owner, audio)]
		}
		tr, _, ok := vkTrackFromAudio(item, fallback)
		if !ok {
			return
		}
		key := strings.ToLower(tr.SourceURL)
		if seen[key] {
			return
		}
		seen[key] = true
		tracks = append(tracks, tr)
	}
	list, _ := playlist["list"].([]any)
	if len(list) == 0 {
		list, _ = root["audios"].([]any)
	}
	for _, item := range list {
		if m, ok := item.(map[string]any); ok {
			appendAudio(m)
		}
	}
	if len(tracks) == 0 {
		ids := vkAudioIDs(firstNonNil(root["audio_ids"], playlist["audio_ids"]))
		if len(ids) > 0 {
			keys = vkAccessKeysByBase(ids)
			items, err := vkAudioBatch(ctx, e.vkClient(), ids)
			if err != nil {
				return nil, vkFailure(err)
			}
			for _, item := range items {
				appendAudio(item)
			}
		}
	}
	if len(tracks) == 0 {
		return nil, fmt.Errorf("%w: в плейлисте VK нет доступных треков", ErrNothingFound)
	}
	if limit := e.MaxPlaylist; limit > 0 && len(tracks) > limit {
		tracks = tracks[:limit]
	}
	return &Result{PlaylistName: name, Tracks: tracks}, nil
}

func (v *vkClient) resolveVKStream(ctx context.Context, id vkTrackID) (*room.ResolvedStream, error) {
	audio, err := vkAudioByID(ctx, v, id.apiParam())
	if err != nil {
		return nil, vkFailure(err)
	}
	raw := strings.TrimSpace(vkString(audio["url"]))
	if raw == "" {
		return nil, fmt.Errorf("%w: VK не вернул ссылку на аудио (трек удалён или закрыт)", ErrNothingFound)
	}
	return vkStream(raw), nil
}

// vkStream builds a proxy cache entry for a signed VK audio URL.
func vkStream(raw string) *room.ResolvedStream {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return nil
	}
	return &room.ResolvedStream{
		URL:       vkMP3URL(raw),
		Headers:   map[string]string{"User-Agent": vkUserAgent},
		ExpiresAt: time.Now().Add(vkStreamTTL),
	}
}

func vkAudioByID(ctx context.Context, v *vkClient, audios string) (map[string]any, error) {
	response, err := v.call(ctx, "audio.getById", map[string]string{"audios": audios})
	if err != nil {
		return nil, err
	}
	switch value := response.(type) {
	case []any:
		for _, item := range value {
			if m, ok := item.(map[string]any); ok {
				return m, nil
			}
		}
		return nil, fmt.Errorf("%w: VK не вернул трек", ErrNothingFound)
	case map[string]any:
		return value, nil
	}
	return nil, fmt.Errorf("%w: VK не вернул трек", ErrNothingFound)
}

func vkAudioBatch(ctx context.Context, v *vkClient, ids []string) ([]map[string]any, error) {
	var out []map[string]any
	for start := 0; start < len(ids); start += 100 {
		end := start + 100
		if end > len(ids) {
			end = len(ids)
		}
		chunk := strings.Join(ids[start:end], ",")
		response, err := v.call(ctx, "audio.getById", map[string]string{"audios": chunk})
		if err != nil {
			return nil, err
		}
		if list, ok := response.([]any); ok {
			for _, item := range list {
				if m, ok := item.(map[string]any); ok {
					out = append(out, m)
				}
			}
		}
	}
	return out, nil
}

// vkAudioIDs normalizes playlist `audio_ids` (objects or plain strings) into
// `owner_audio_key` values accepted by audio.getById.
func vkAudioIDs(value any) []string {
	var ids []string
	switch list := value.(type) {
	case []any:
		for _, item := range list {
			switch entry := item.(type) {
			case string:
				if entry = strings.TrimSpace(entry); entry != "" {
					ids = append(ids, entry)
				}
			case map[string]any:
				if raw := strings.TrimSpace(vkString(entry["audio_id"])); raw != "" {
					ids = append(ids, raw)
					continue
				}
				owner, okOwner := vkInt64(entry["owner_id"])
				audio, okAudio := vkInt64(entry["id"])
				if !okOwner || !okAudio {
					continue
				}
				value := fmt.Sprintf("%d_%d", owner, audio)
				if key := firstNonEmptyString(vkString(entry["access_key"]), vkString(entry["access_hash"])); key != "" {
					value += "_" + key
				}
				ids = append(ids, value)
			}
		}
	case []string:
		for _, entry := range list {
			if entry = strings.TrimSpace(entry); entry != "" {
				ids = append(ids, entry)
			}
		}
	}
	return ids
}

func vkAccessKeysByBase(ids []string) map[string]string {
	out := map[string]string{}
	for _, raw := range ids {
		parts := strings.SplitN(raw, "_", 3)
		if len(parts) == 3 && parts[2] != "" {
			out[parts[0]+"_"+parts[1]] = parts[2]
		}
	}
	return out
}

func vkTrackFromAudio(m map[string]any, fallbackAccessKey string) (model.Track, string, bool) {
	audioID, ok := vkInt64(m["id"])
	if !ok {
		return model.Track{}, "", false
	}
	ownerID, _ := vkInt64(m["owner_id"])
	key := firstNonEmptyString(vkString(m["access_key"]), vkString(m["access_hash"]), fallbackAccessKey)
	id := vkTrackID{ownerID: ownerID, audioID: audioID, accessKey: key}

	title := strings.TrimSpace(vkString(m["title"]))
	if title == "" {
		title = "Без названия"
	}
	artist := strings.TrimSpace(vkString(m["artist"]))
	var duration *float64
	if value, ok := vkFloat(m["duration"]); ok && value > 0 {
		duration = &value
	}
	source := "VK"
	tr := model.Track{
		ID:        room.NewTrackID(),
		Title:     title,
		Artist:    artist,
		Duration:  duration,
		SourceURL: id.sourceURL(),
		Source:    &source,
	}
	if thumb := vkThumbnail(m); thumb != "" {
		tr.ThumbnailURL = &thumb
	}
	return tr, vkString(m["url"]), true
}

func vkThumbnail(m map[string]any) string {
	album, _ := m["album"].(map[string]any)
	if album == nil {
		return ""
	}
	if thumb, ok := album["thumb"].(map[string]any); ok {
		for _, key := range []string{"photo_1200", "photo_600", "photo_300", "photo_270", "photo_130", "photo_75"} {
			if value := strings.TrimSpace(vkString(thumb[key])); value != "" {
				return value
			}
		}
		for _, key := range sortedKeys(thumb) {
			if value := strings.TrimSpace(vkString(thumb[key])); strings.HasPrefix(value, "http") {
				return value
			}
		}
	}
	for _, key := range []string{"thumb_url", "photo_600", "photo_300", "cover_url"} {
		if value := strings.TrimSpace(vkString(album[key])); strings.HasPrefix(value, "http") {
			return value
		}
	}
	return ""
}

func sortedKeys(m map[string]any) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	// Deterministic order keeps thumbnails stable across runs.
	for i := 1; i < len(keys); i++ {
		for j := i; j > 0 && keys[j] < keys[j-1]; j-- {
			keys[j], keys[j-1] = keys[j-1], keys[j]
		}
	}
	return keys
}

// vkMP3URL converts VK's HLS link (`…/<hash>/audios/<hash>/index.m3u8?extra=…`)
// into the plain mp3 counterpart (`…/audios/<hash>.mp3?extra=…`), which the
// proxy can range-serve and clients can seek in.
func vkMP3URL(raw string) string {
	if index := strings.IndexByte(raw, '?'); index >= 0 {
		path, query := raw[:index], raw[index:]
		converted := vkMP3Path(path)
		if converted == path {
			return raw
		}
		return converted + query
	}
	return vkMP3Path(raw)
}

var vkHLSRe = regexp.MustCompile(`(?i)/[0-9a-f]+(/audios)?/([0-9a-f]+)/index\.m3u8`)

func vkMP3Path(path string) string {
	if !strings.Contains(strings.ToLower(path), ".m3u8") || !vkHLSRe.MatchString(path) {
		return path
	}
	return vkHLSRe.ReplaceAllString(path, "$1/$2.mp3")
}

// vkFailure maps VK transport/API errors onto extractor errors with readable
// Russian text.
func vkFailure(err error) error {
	var api *vkAPIError
	if errors.As(err, &api) {
		switch api.code {
		case 15, 18, 30:
			return fmt.Errorf("%w: VK: нет публичного доступа к треку или плейлисту (%s)", ErrNothingFound, api.message)
		case 100, 201:
			return fmt.Errorf("%w: VK: трек или плейлист не найден (%s)", ErrNothingFound, api.message)
		case 6, 9, 29:
			return fmt.Errorf("%w: VK: слишком много запросов, повторите позже", ErrToolFailed)
		}
		return fmt.Errorf("%w: VK API: %s (код %d)", ErrToolFailed, api.message, api.code)
	}
	if errors.Is(err, ErrNothingFound) || errors.Is(err, ErrToolFailed) || errors.Is(err, ErrInvalidURL) {
		return err
	}
	if errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded) {
		return fmt.Errorf("%w: VK: запрос отменён", ErrToolFailed)
	}
	return fmt.Errorf("%w: VK: %s", ErrToolFailed, err.Error())
}

// ----------------------------------------------------------------- helpers ---

func vkString(value any) string {
	switch v := value.(type) {
	case string:
		return v
	case json.Number:
		return v.String()
	case float64:
		return strconv.FormatFloat(v, 'f', -1, 64)
	case int64:
		return strconv.FormatInt(v, 10)
	}
	return ""
}

func vkInt64(value any) (int64, bool) {
	switch v := value.(type) {
	case float64:
		return int64(v), true
	case int64:
		return v, true
	case int:
		return int64(v), true
	case json.Number:
		n, err := v.Int64()
		return n, err == nil
	case string:
		n, err := strconv.ParseInt(strings.TrimSpace(v), 10, 64)
		return n, err == nil
	}
	return 0, false
}

func vkFloat(value any) (float64, bool) {
	switch v := value.(type) {
	case float64:
		return v, true
	case int64:
		return float64(v), true
	case int:
		return float64(v), true
	case json.Number:
		n, err := v.Float64()
		return n, err == nil
	case string:
		n, err := strconv.ParseFloat(strings.TrimSpace(v), 64)
		return n, err == nil
	}
	return 0, false
}

func firstNonNil(values ...any) any {
	for _, value := range values {
		if value != nil {
			return value
		}
	}
	return nil
}
