package stream

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
	"time"
)

func testManager(t *testing.T, debounce time.Duration) *Manager {
	t.Helper()
	secret := make([]byte, 32)
	for i := range secret {
		secret[i] = byte(i + 7)
	}
	m := NewManager(Options{
		DataDir: t.TempDir(), Secret: secret, TicketTTL: time.Minute,
		ChatSaveDebounce: debounce,
	})
	t.Cleanup(m.Stop)
	return m
}

// chatOnDisk reads the persisted record's chat back (nil when the file is gone).
func chatOnDisk(t *testing.T, m *Manager, id string) []Message {
	t.Helper()
	raw, err := os.ReadFile(m.docPath(id))
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		t.Fatal(err)
	}
	var d doc
	if err := json.Unmarshal(raw, &d); err != nil {
		t.Fatal(err)
	}
	return d.Chat
}

func texts(msgs []Message) []string {
	out := make([]string, 0, len(msgs))
	for _, msg := range msgs {
		out = append(out, msg.Text)
	}
	return out
}

// With a debounce window the record must be written once per settled burst,
// not once per message, and every message must be in the coalesced write.
func TestChatSaveDebounceCoalesces(t *testing.T) {
	m := testManager(t, 150*time.Millisecond)
	st, err := m.Create("Дебат")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddChat("ник", "раз", false, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddChat("ник", "два", false, 0); err != nil {
		t.Fatal(err)
	}
	// Still inside the window: only the initial Create record is on disk.
	if msgs := chatOnDisk(t, m, st.ID()); len(msgs) != 0 {
		t.Fatalf("debounced write reached disk too early: %v", texts(msgs))
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		if msgs := chatOnDisk(t, m, st.ID()); len(msgs) == 2 {
			if texts(msgs)[0] != "раз" || texts(msgs)[1] != "два" {
				t.Fatalf("coalesced content wrong: %v", texts(msgs))
			}
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("debounced save never landed: %v", texts(chatOnDisk(t, m, st.ID())))
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// ChatSaveDebounce <= 0 keeps the old synchronous behaviour: the write has
// happened by the time the mutation returns.
func TestChatSaveSynchronousWhenDebounceDisabled(t *testing.T) {
	for _, debounce := range []time.Duration{0, -1} {
		m := testManager(t, debounce)
		st, err := m.Create("Синхрон")
		if err != nil {
			t.Fatal(err)
		}
		if _, err := st.AddChat("ник", "мгновенно", false, 0); err != nil {
			t.Fatal(err)
		}
		if msgs := chatOnDisk(t, m, st.ID()); len(msgs) != 1 || msgs[0].Text != "мгновенно" {
			t.Fatalf("debounce=%v: synchronous save missing: %v", debounce, texts(msgs))
		}
		m.Stop()
	}
}

// Delete must win races against in-flight debounced writes (and the one-minute
// deleted-set entries): the record never comes back from a stale timer.
func TestStreamDeleteWinsOverLateSave(t *testing.T) {
	m := testManager(t, 80*time.Millisecond)
	st, err := m.Create("Гонка")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddChat("ник", "до удаления", false, 0); err != nil {
		t.Fatal(err)
	}
	if err := m.Delete(st.ID()); err != nil {
		t.Fatal(err)
	}
	time.Sleep(400 * time.Millisecond)
	if _, err := os.Stat(m.docPath(st.ID())); !os.IsNotExist(err) {
		t.Fatalf("late debounced save resurrected the deleted record (err=%v)", err)
	}
	// The mutation hook itself must also not write back after Delete.
	if _, err := st.AddChat("ник", "после удаления", false, 0); err != nil {
		t.Fatal(err)
	}
	if msgs := chatOnDisk(t, m, st.ID()); msgs != nil {
		t.Fatalf("deleted stream got a new record: %v", texts(msgs))
	}
}

// Stop (server shutdown) flushes pending writes so no acknowledged message is
// lost even when the debounce window was still open.
func TestStreamManagerStopFlushesPending(t *testing.T) {
	m := testManager(t, time.Hour) // would never fire within the test
	st, err := m.Create("Флеш")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddChat("ник", "успеем на диск", false, 0); err != nil {
		t.Fatal(err)
	}
	m.Stop()
	msgs := chatOnDisk(t, m, st.ID())
	if len(msgs) != 1 || msgs[0].Text != "успеем на диск" {
		t.Fatalf("Stop lost a pending chat write: %v", texts(msgs))
	}
}

// The rune limit rejects over-long text before anything is stored, and the
// old silent 500-rune truncation is gone (plan §2).
func TestStreamChatLengthLimit(t *testing.T) {
	m := testManager(t, 0)
	st, err := m.Create("Лимиты")
	if err != nil {
		t.Fatal(err)
	}
	long := strings.Repeat("а", 6)
	if _, err := st.AddChat("ник", long, false, 5); !errors.Is(err, ErrChatTooLong) {
		t.Fatalf("over-limit text accepted: %v (%v)", err, long)
	}
	if len(st.Messages()) != 0 {
		t.Fatal("rejected message reached history")
	}
	if _, err := st.AddChat("ник", "ровно", false, 5); err != nil {
		t.Fatalf("exact-limit text rejected: %v", err)
	}
	// maxRunes <= 0 means no limit: 900 runes must be stored intact.
	wide := strings.Repeat("й", 900)
	msg, err := st.AddChat("ник", wide, false, 0)
	if err != nil {
		t.Fatalf("no-limit long text rejected: %v", err)
	}
	if len([]rune(msg.Text)) != 900 {
		t.Fatalf("sanitizeChat still truncates: %d runes", len([]rune(msg.Text)))
	}
	// Control characters are stripped outright (no placeholder space); tabs
	// and newlines collapse to spaces.
	msg, err = st.AddChat("ник", " a\x00b\tc\x7f ", false, 0)
	if err != nil {
		t.Fatal(err)
	}
	if msg.Text != "ab c" {
		t.Fatalf("sanitizeChat output: %q", msg.Text)
	}
}
