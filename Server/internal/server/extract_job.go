package server

import (
	"context"
	"errors"
	"fmt"
	"log"
	"strings"
	"time"

	"soundlink/server/internal/extract"
	"soundlink/server/internal/room"
)

// extractInBackground parses a remote source without blocking the HTTP/WS
// caller. Results land in the room through the normal mutation hooks (queue/
// state broadcast); failures are pushed as `error` messages to room listeners.
func (s *Server) extractInBackground(rm *room.Room, rawURL string, allowLocal bool) {
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
		defer cancel()
		res, err := s.ex.ExtractWithOptions(ctx, rawURL, extract.ExtractOptions{AllowLocalFiles: allowLocal})
		if err != nil {
			log.Printf("extract %s (%s): %v", rm.ID(), shortenURL(rawURL), err)
			s.hub.push(rm.ID(), map[string]any{
				"type":    "error",
				"code":    "extract_failed",
				"message": extractUserMessage(err),
				"input":   shortenURL(rawURL),
			})
			return
		}
		for id, st := range res.Streams {
			if len(id) == 36 { // server-minted UUIDs only
				// Publish the URL only after it has been probed: a fresh
				// googlevideo link 403s for the first ~1–2 seconds.
				s.sm.Seed(ctx, rm, id, st)
			}
		}
		rm.AddTracks(res.Tracks)
	}()
}

// extractUserMessage maps extractor errors to short user-facing Russian text.
func extractUserMessage(err error) string {
	switch {
	case errors.Is(err, extract.ErrToolMissing):
		return "На сервере не установлен yt-dlp — этот источник недоступен"
	case errors.Is(err, extract.ErrNothingFound):
		if detail := errorDetail(err, extract.ErrNothingFound); detail != "" {
			return "В источнике не найдено аудио: " + detail
		}
		return "В ссылке не найдено аудио"
	case errors.Is(err, extract.ErrInvalidURL):
		return "Не удалось распознать ссылку"
	case errors.Is(err, extract.ErrTooLarge):
		return "Ответ источника слишком большой"
	case errors.Is(err, extract.ErrToolFailed):
		detail := errorDetail(err, extract.ErrToolFailed)
		if detail == "" {
			detail = err.Error()
		}
		return "Сервер не смог обработать источник: " + detail
	case errors.Is(err, extract.ErrUnsupported):
		return strings.TrimPrefix(err.Error(), "unsupported media format: ")
	case errors.Is(err, extract.ErrLocalFilesDisabled):
		return "Локальные файлы не разрешены на этом сервере"
	case errors.Is(err, extract.ErrLocalFilesHostOnly):
		return "Локальные файлы может добавлять только хост комнаты"
	case errors.Is(err, extract.ErrLocalFileNotFound):
		if detail := errorDetail(err, extract.ErrLocalFileNotFound); detail != "" {
			return "Локальный файл не найден на сервере: " + detail
		}
		return "Локальный файл не найден на сервере"
	default:
		return "Не удалось обработать источник"
	}
}

// errorDetail returns the text that follows the sentinel in a wrapped error
// ("" for the bare sentinel).
func errorDetail(err error, sentinel error) string {
	text := err.Error()
	prefix := sentinel.Error()
	if !strings.HasPrefix(text, prefix) {
		return ""
	}
	detail := strings.TrimSpace(strings.TrimPrefix(text, prefix))
	detail = strings.TrimSpace(strings.TrimPrefix(detail, ":"))
	if detail == prefix {
		return ""
	}
	return detail
}

func shortenURL(raw string) string {
	if len([]rune(raw)) <= 80 {
		return raw
	}
	rs := []rune(raw)
	return fmt.Sprintf("%s…", string(rs[:77]))
}
