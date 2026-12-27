package server

import (
	"fmt"
	"testing"

	"soundlink/server/internal/extract"
)

func TestExtractUserMessage(t *testing.T) {
	cases := []struct {
		err  error
		want string
	}{
		{
			err:  fmt.Errorf("%w: VK: нет публичного доступа к треку", extract.ErrNothingFound),
			want: "В источнике не найдено аудио: VK: нет публичного доступа к треку",
		},
		{
			err:  extract.ErrNothingFound,
			want: "В ссылке не найдено аудио",
		},
		{
			err:  fmt.Errorf("%w: VK: слишком много запросов", extract.ErrToolFailed),
			want: "Сервер не смог обработать источник: VK: слишком много запросов",
		},
		{
			err:  extract.ErrInvalidURL,
			want: "Не удалось распознать ссылку",
		},
	}
	for _, c := range cases {
		if got := extractUserMessage(c.err); got != c.want {
			t.Fatalf("extractUserMessage(%v) = %q, want %q", c.err, got, c.want)
		}
	}
}
