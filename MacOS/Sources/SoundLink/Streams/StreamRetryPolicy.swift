import Foundation

/// Pure backoff policy for the stream-side reconnect loops, mirroring the room
/// connection retry shape in `RoomsStore` (exponential intervals with ±20%
/// jitter so clients that lost the same server do not reconnect in a
/// synchronised burst). Kept free of store state so the tests can pin every
/// boundary.
enum StreamRetryPolicy {
    /// First recovery wait; each attempt doubles it.
    static let initialInterval: TimeInterval = 1.5
    /// Hard cap for the interval growth.
    static let maxInterval: TimeInterval = 30
    /// ±20 % multiplicative jitter.
    static let jitterRange: ClosedRange<Double> = 0.8...1.2
    /// Same attempt/time budget as the room reconnect policy in RoomsStore
    /// (6 attempts, 120 s window) — the live-listener recovery gives up once
    /// it is exhausted and offers a manual retry instead.
    static let maxAttempts = 6
    static let window: TimeInterval = 120

    /// Deterministic interval for `attempt` (1-based) before jitter.
    static func baseInterval(attempt: Int) -> TimeInterval {
        guard attempt > 1 else { return initialInterval }
        return min(initialInterval * pow(2.0, Double(attempt - 1)), maxInterval)
    }

    /// Interval for the attempt with jitter applied. `factor` is injectable so
    /// the tests can pin exact delays; production draws it from the ±20 %
    /// window.
    static func interval(attempt: Int, factor: Double = .random(in: jitterRange)) -> TimeInterval {
        baseInterval(attempt: attempt) * factor
    }

    /// Whether another attempt fits the budget given the attempts already made
    /// and the seconds elapsed since the first failure. Ingest reconnects do
    /// not consult this: they keep retrying (at the capped cadence) while the
    /// panel is open.
    static func allowsNextAttempt(after attempts: Int, elapsed: TimeInterval) -> Bool {
        attempts < maxAttempts && elapsed < window
    }
}
