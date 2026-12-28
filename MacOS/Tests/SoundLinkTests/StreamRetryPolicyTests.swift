import XCTest
@testable import SoundLink

/// Pins the pure backoff policy shared by the live-listener recovery and the
/// ingest reconnect loop, mirroring how `RoomRetryPolicyTests` pins the room
/// error contract (static functions, no runtime needed).
final class StreamRetryPolicyTests: XCTestCase {
    func testGrowthStartsAtOnePointFiveAndCapsAtThirty() {
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 1), 1.5, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 2), 3.0, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 3), 6.0, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 4), 12.0, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 5), 24.0, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 6), 30.0, accuracy: 0.001)
        // Ingest retries unbounded while its panel is open: growth saturates,
        // the interval must never exceed the cap.
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 7), 30.0, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 100), 30.0, accuracy: 0.001)
    }

    func testZeroAndNegativeAttemptsClampToTheInitialInterval() {
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: 0), 1.5, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.baseInterval(attempt: -3), 1.5, accuracy: 0.001)
    }

    func testJitterIsPlusMinusTwentyPercent() {
        XCTAssertEqual(StreamRetryPolicy.interval(attempt: 1, factor: 0.8), 1.2, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.interval(attempt: 1, factor: 1.2), 1.8, accuracy: 0.001)
        XCTAssertEqual(StreamRetryPolicy.interval(attempt: 4, factor: 0.5), 6.0, accuracy: 0.001)
        // The production default must draw strictly inside the jitter window.
        for attempt in 1...8 {
            let base = StreamRetryPolicy.baseInterval(attempt: attempt)
            for _ in 0..<64 {
                let value = StreamRetryPolicy.interval(attempt: attempt)
                XCTAssertGreaterThanOrEqual(value, base * StreamRetryPolicy.jitterRange.lowerBound - 0.0001)
                XCTAssertLessThanOrEqual(value, base * StreamRetryPolicy.jitterRange.upperBound + 0.0001)
            }
        }
    }

    func testLiveListenerBudgetMatchesTheRoomPolicy() {
        XCTAssertEqual(StreamRetryPolicy.maxAttempts, 6)
        XCTAssertEqual(StreamRetryPolicy.window, 120, accuracy: 0.001)
        XCTAssertTrue(StreamRetryPolicy.allowsNextAttempt(after: 0, elapsed: 0))
        XCTAssertTrue(StreamRetryPolicy.allowsNextAttempt(after: 5, elapsed: 119.9))
        // Attempt count exhausted before the window still stops the loop.
        XCTAssertFalse(StreamRetryPolicy.allowsNextAttempt(after: 6, elapsed: 1))
        // Window exhausted before the attempts do.
        XCTAssertFalse(StreamRetryPolicy.allowsNextAttempt(after: 1, elapsed: 120))
        XCTAssertFalse(StreamRetryPolicy.allowsNextAttempt(after: 7, elapsed: 300))
    }
}
