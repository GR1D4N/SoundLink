import XCTest
@testable import SoundLink

/// Wire-schema tests: the client tolerates older servers (null fields) but must
/// keep encoding exactly the shared Track schema (Server internal/model/model.go).
final class WireSchemaTests: XCTestCase {
    /// Byte-for-byte the fixture the server tests use.
    private let trackJSON = """
    {"id":"11111111-1111-4111-8111-111111111111","title":"T","artist":"A","duration":12.5,"sourceURL":"https://example.com/a.mp3","streamURL":"https://cdn.example.com/a.mp3","thumbnailURL":"https://cdn.example.com/a.jpg","source":"Direct","isDirect":true,"addedAt":"2026-12-27T07:08:21.352Z"}
    """

    // MARK: - Track contract

    func testTrackDecodesServerFixture() throws {
        let data = Data(trackJSON.utf8)
        let track = try RoomJSON.decoder.decode(Track.self, from: data)

        XCTAssertEqual(track.id, UUID(uuidString: "11111111-1111-4111-8111-111111111111"))
        XCTAssertEqual(track.title, "T")
        XCTAssertEqual(track.artist, "A")
        XCTAssertEqual(track.duration, 12.5)
        XCTAssertEqual(track.sourceURL, "https://example.com/a.mp3")
        XCTAssertEqual(track.streamURL, "https://cdn.example.com/a.mp3")
        XCTAssertEqual(track.thumbnailURL, "https://cdn.example.com/a.jpg")
        XCTAssertEqual(track.source, "Direct")
        XCTAssertEqual(track.isDirect, true)
        XCTAssertEqual(track.addedAt, RoomJSON.fractional.date(from: "2026-12-27T07:08:21.352Z"))
    }

    func testTrackEncodesExactSchema() throws {
        let data = Data(trackJSON.utf8)
        let track = try RoomJSON.decoder.decode(Track.self, from: data)
        let encoded = try RoomJSON.encoder.encode(track)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: encoded) as? [String: Any])

        XCTAssertEqual(Set(object.keys), [
            "id", "title", "artist", "duration", "sourceURL", "streamURL",
            "thumbnailURL", "source", "isDirect", "addedAt"
        ])
        XCTAssertEqual(object["title"] as? String, "T")
        XCTAssertEqual(object["duration"] as? Double, 12.5)
        XCTAssertEqual(object["isDirect"] as? Bool, true)
        XCTAssertEqual(object["addedAt"] as? String, "2026-12-27T07:08:21.352Z")
    }

    func testTrackRequiresSourceURL() {
        let broken = Data(#"{"id":"11111111-1111-4111-8111-111111111111","title":"T"}"#.utf8)
        XCTAssertThrowsError(try RoomJSON.decoder.decode(Track.self, from: broken))
    }

    // MARK: - RoomPublic tolerance

    func testRoomPublicToleratesNullQueueAndMissingPlayback() throws {
        let json = Data("""
        {"id":"AbCdEf012345","name":"Комната","queue":null,"tracks":null}
        """.utf8)
        let room = try RoomJSON.decoder.decode(RoomPublic.self, from: json)

        XCTAssertEqual(room.id, "AbCdEf012345")
        XCTAssertEqual(room.name, "Комната")
        XCTAssertEqual(room.queue, [])
        XCTAssertEqual(room.tracks, [])
        XCTAssertEqual(room.collaborative, true)          // default for a missing field
        XCTAssertEqual(room.playback, .stopped)           // missing playback is not fatal
    }

    func testRoomPublicDecodesFullPayload() throws {
        let json = Data("""
        {"id":"AbCdEf012345","name":"R","createdAt":"2026-12-27T07:08:21Z",
         "collaborative":false,"tracks":[],"queue":["11111111-1111-4111-8111-111111111111"],
         "playback":{"status":"playing","position":4.5,"updatedAt":1766828901352,"repeat":true}}
        """.utf8)
        let room = try RoomJSON.decoder.decode(RoomPublic.self, from: json)

        XCTAssertEqual(room.collaborative, false)
        XCTAssertEqual(room.queue.count, 1)
        XCTAssertEqual(room.createdAt, RoomJSON.plain.date(from: "2026-12-27T07:08:21Z"))
        XCTAssertEqual(room.playback.status, "playing")
        XCTAssertEqual(room.playback.position, 4.5)
        XCTAssertEqual(room.playback.updatedAtMs, 1_766_828_901_352)
        XCTAssertEqual(room.playback.repeatOne, true)
    }

    // MARK: - RoomPlayback

    func testPlaybackUsesUpdatedAtOnTheWire() throws {
        let playback = RoomPlayback(trackID: "x", status: "playing", position: 1, updatedAtMs: 42, repeatOne: false)
        let data = try RoomJSON.encoder.encode(playback)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])

        XCTAssertEqual(object["updatedAt"] as? Int64, 42)
        XCTAssertNil(object["updatedAtMs"])
        XCTAssertEqual(object["repeat"] as? Bool, false)

        let decoded = try RoomJSON.decoder.decode(RoomPlayback.self, from: data)
        XCTAssertEqual(decoded.updatedAtMs, 42)
        XCTAssertEqual(decoded.trackID, "x")
    }

    func testPlaybackTolerantDefaults() throws {
        let decoded = try RoomJSON.decoder.decode(RoomPlayback.self, from: Data("{}".utf8))
        XCTAssertEqual(decoded, .stopped)
    }

    func testPlaybackShuffleOrderRoundTrip() throws {
        let raw = Data(#"{"trackID":"b","status":"playing","position":0,"updatedAt":1,"repeat":false,"shuffleOrder":["b","a","c"]}"#.utf8)
        let decoded = try RoomJSON.decoder.decode(RoomPlayback.self, from: raw)
        XCTAssertEqual(decoded.shuffleOrder, ["b", "a", "c"])

        let data = try RoomJSON.encoder.encode(decoded)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(object["shuffleOrder"] as? [String], ["b", "a", "c"])

        // A playback without a shuffle permutation must not emit the key.
        let plain = try RoomJSON.encoder.encode(RoomPlayback.stopped)
        let plainObject = try XCTUnwrap(JSONSerialization.jsonObject(with: plain) as? [String: Any])
        XCTAssertNil(plainObject["shuffleOrder"])
    }

    // MARK: - Socket envelopes

    func testRoomSocketMessageQueueRevIsInt() throws {
        let message = try XCTUnwrap(RoomSocketMessage(json: Data(#"{"type":"welcome","queueRev":7,"listeners":3}"#.utf8)))
        XCTAssertEqual(message.kind, .welcome)
        XCTAssertEqual(message.queueRev, 7)
        XCTAssertEqual(message.listeners, 3)
        XCTAssertNil(message.playback)
    }

    func testRoomSocketMessageDecodesStatePayload() throws {
        let json = """
        {"type":"state","queueRev":2,"playback":{"status":"paused","position":9,"updatedAt":5},
         "tracks":[\(trackJSON)],"queue":["11111111-1111-4111-8111-111111111111"]}
        """
        let message = try XCTUnwrap(RoomSocketMessage(json: Data(json.utf8)))
        XCTAssertEqual(message.kind, .state)
        XCTAssertEqual(message.queueRev, 2)
        XCTAssertEqual(message.playback?.status, "paused")
        XCTAssertEqual(message.tracks?.count, 1)
        XCTAssertEqual(message.queueIDs?.count, 1)
    }

    func testStreamPublicToleratesMissingFields() throws {
        let stream = try StreamJSON.decoder.decode(
            StreamPublic.self,
            from: Data(#"{"id":"AbCdEf012345","name":"Эфир"}"#.utf8)
        )
        XCTAssertEqual(stream.name, "Эфир")
        XCTAssertEqual(stream.live, false)
        XCTAssertEqual(stream.listeners, 0)
        XCTAssertNil(stream.createdAt)
    }

    func testStreamChatMessageDateFromMillis() throws {
        let message = try StreamJSON.decoder.decode(
            StreamChatMessage.self,
            from: Data(#"{"id":"m1","nick":"n","text":"привет","at":1766828901352,"host":true}"#.utf8)
        )
        XCTAssertEqual(message.text, "привет")
        XCTAssertEqual(message.date.timeIntervalSince1970, 1_766_828_901.352, accuracy: 0.001)
    }
}
