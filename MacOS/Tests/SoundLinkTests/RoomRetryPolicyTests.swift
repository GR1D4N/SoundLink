import XCTest
@testable import SoundLink

/// Pins the client's interpretation of the server's stream error contract
/// (Server/internal/server/stream.go): 403 is a ticket problem, 503 means the
/// upstream is not ready yet, 502 means the cached CDN URL is unusable.
@MainActor
final class RoomRetryPolicyTests: XCTestCase {
    func testTicketFailureGetsANewTicket() {
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 403), .newTicket)
    }

    func testNotReadyRetriesTheSameURL() {
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 503), .sameURL)
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 408), .sameURL)
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 429), .sameURL)
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 500), .sameURL)
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 599), .sameURL)
    }

    func testUnavailableSourceAsksForAFreshResolution() {
        XCTAssertEqual(AudioPlayer.roomReloadAction(forHTTPStatus: 502), .fresh)
    }

    func testMissingRoomOrTrackStops() {
        XCTAssertNil(AudioPlayer.roomReloadAction(forHTTPStatus: 404))
        XCTAssertNil(AudioPlayer.roomReloadAction(forHTTPStatus: 410))
        XCTAssertNil(AudioPlayer.roomReloadAction(forHTTPStatus: 400))
        XCTAssertNil(AudioPlayer.roomReloadAction(forHTTPStatus: nil))
    }
}
