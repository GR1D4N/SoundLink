import XCTest
@testable import SoundLink

/// Pins the client half of the chat contract (§2.2 of the improvement plan):
/// the 1000-rune hard limit and the `retryAfter` cooldown math that both the
/// WebSocket and the REST fallback feed into. Pure statics, no store runtime.
@MainActor
final class StreamChatPolicyTests: XCTestCase {
    func testShortDraftPassesThroughUnchanged() {
        XCTAssertEqual(StreamsStore.chatMaxChars, 1000)
        XCTAssertEqual(StreamsStore.clampedChatDraft("привет"), "привет")
        let exact = String(repeating: "a", count: 1000)
        XCTAssertEqual(StreamsStore.clampedChatDraft(exact), exact)
    }

    func testOverlongDraftIsClippedToTheServerLimit() {
        let long = String(repeating: "a", count: 1500)
        XCTAssertEqual(StreamsStore.clampedChatDraft(long).unicodeScalars.count, 1000)
    }

    /// Chat login nicks are capped at 15 scalars, mirroring the server's
    /// `MaxNickRunes`; an exact-length nick survives untouched.
    func testNickIsClippedToTheServerLimit() {
        XCTAssertEqual(StreamsStore.nickMaxChars, 15)
        XCTAssertEqual(StreamsStore.clampedNick("Аня"), "Аня")
        let exact = String(repeating: "а", count: 15)
        XCTAssertEqual(StreamsStore.clampedNick(exact), exact)
        let long = String(repeating: "😀", count: 20)
        XCTAssertEqual(StreamsStore.clampedNick(long).unicodeScalars.count, 15)
    }

    /// The server counts Go runes; Swift unicode scalars map one-to-one to them
    /// (an emoji is ONE scalar despite two UTF-16 units), so a 1000-emoji draft
    /// is legal while a 1200-emoji draft clips to exactly 1000.
    func testClampCountsUnicodeScalarsLikeServerRunes() {
        let atLimit = String(repeating: "😀", count: 1000)
        XCTAssertEqual(StreamsStore.clampedChatDraft(atLimit), atLimit)
        let over = String(repeating: "😀", count: 1200)
        let clamped = StreamsStore.clampedChatDraft(over)
        XCTAssertEqual(clamped.unicodeScalars.count, 1000)
        XCTAssertEqual(clamped.count, 1000) // grapheme-based counting would have clipped differently
    }

    func testCooldownDeadlineDerivesFromServerTimeWhenAvailable() {
        let serverMs = 1_700_000_000_000.0
        let deadline = StreamsStore.chatCooldownDeadline(
            retryAfterMs: 5000,
            serverTimeMs: serverMs,
            now: Date(timeIntervalSince1970: 0)
        )
        // server wall clock + 5 s retryAfter + 0.5 s client margin (§2.2).
        XCTAssertEqual(deadline.timeIntervalSince1970, 1_700_000_005.5, accuracy: 0.001)
    }

    func testCooldownDeadlineFallsBackToLocalNowWithoutServerTime() {
        let now = Date(timeIntervalSince1970: 1000)
        let deadline = StreamsStore.chatCooldownDeadline(retryAfterMs: 2000, serverTimeMs: nil, now: now)
        XCTAssertEqual(deadline.timeIntervalSince1970, 1002.5, accuracy: 0.001)
    }

    func testMissingRetryAfterStillLocksForTheMarginOnly() {
        let now = Date(timeIntervalSince1970: 500)
        let deadline = StreamsStore.chatCooldownDeadline(retryAfterMs: nil, serverTimeMs: nil, now: now)
        XCTAssertEqual(deadline.timeIntervalSince1970, 500.5, accuracy: 0.001)
    }

    func testChatPolicyCodesCoverTheContract() {
        XCTAssertEqual(
            StreamsStore.chatPolicyCodes,
            ["chat_too_long", "rate_limited", "chat_muted", "chat_kicked"]
        )
    }

    func testErrorMessageExposesRetryAfterAndServerTime() throws {
        let json = Data(
            """
            {"type":"error","code":"rate_limited","message":"m","retryAfter":4200,"serverTime":1700000000000}
            """.utf8
        )
        let message = try XCTUnwrap(StreamSocketMessage(json: json))
        XCTAssertEqual(message.errorCode, "rate_limited")
        XCTAssertEqual(message.retryAfterMs, 4200)
        XCTAssertEqual(message.serverTimeMs, 1_700_000_000_000)
    }

    func testErrorMessageWithoutCooldownFieldsDecodesAsNil() throws {
        let json = Data(#"{"type":"error","code":"chat_too_long","message":"длинно"}"#.utf8)
        let message = try XCTUnwrap(StreamSocketMessage(json: json))
        XCTAssertNil(message.retryAfterMs)
        XCTAssertNil(message.serverTimeMs)
    }

    /// The REST rejection must survive the generic status mapping as a code +
    /// cooldown, exactly like the WS message (one policy, two transports).
    func testRestChatRejectionMapsToChatPolicyError() {
        let body = Data(#"{"error":"chat_muted","retryAfter":60000,"message":"бан"}"#.utf8)
        let response = HTTPURLResponse(
            url: URL(string: "https://example.com/api/v1/streams/x/chat")!,
            statusCode: 403,
            httpVersion: nil,
            headerFields: nil
        )!
        XCTAssertThrowsError(try StreamsStore.validate(body, response)) { error in
            guard case StreamError.chatPolicy(let code, let message, let retryAfterMs) = error else {
                return XCTFail("expected chatPolicy, got \(error)")
            }
            XCTAssertEqual(code, "chat_muted")
            XCTAssertEqual(message, "бан")
            XCTAssertEqual(retryAfterMs, 60000)
        }
    }

    /// A 429 that only carries `Retry-After` in seconds (the REST hint shape)
    /// is normalised to milliseconds.
    func testRestRetryAfterHeaderIsNormalisedToMilliseconds() {
        let body = Data(#"{"error":"rate_limited"}"#.utf8)
        let response = HTTPURLResponse(
            url: URL(string: "https://example.com/api/v1/streams/x/chat")!,
            statusCode: 429,
            httpVersion: nil,
            headerFields: ["Retry-After": "7"]
        )!
        XCTAssertThrowsError(try StreamsStore.validate(body, response)) { error in
            guard case StreamError.chatPolicy(let code, _, let retryAfterMs) = error else {
                return XCTFail("expected chatPolicy, got \(error)")
            }
            XCTAssertEqual(code, "rate_limited")
            XCTAssertEqual(retryAfterMs, 7000)
        }
    }
}
