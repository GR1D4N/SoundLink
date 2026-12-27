import XCTest
@testable import SoundLink

final class ConfigTransferTests: XCTestCase {
    private func makeTrack(
        title: String = "T",
        link: String = "https://example.com/a.mp3",
        addedAt: Date = ConfigTransferTests.fixedDate
    ) -> Track {
        Track(
            id: UUID(uuidString: "11111111-1111-4111-8111-111111111111")!,
            title: title,
            artist: "A",
            duration: 12.5,
            sourceURL: link,
            streamURL: "https://cdn.example.com/a.mp3",
            thumbnailURL: "https://cdn.example.com/a.jpg",
            source: "Direct",
            isDirect: true,
            addedAt: addedAt
        )
    }

    static let fixedDate = ISO8601DateFormatter().date(from: "2026-12-27T07:08:21Z")!

    // MARK: - Envelope round-trips

    func testLibraryRoundTrip() throws {
        let track = makeTrack()
        let playlist = Playlist(name: "Плейлист", trackIDs: [track.id], createdAt: Self.fixedDate)
        let data = try ConfigTransfer.encode(kind: .library, tracks: [track], playlists: [playlist])

        let config = try ConfigTransfer.decode(data)
        XCTAssertEqual(config.kind, .library)
        XCTAssertEqual(config.tracks, [track])
        XCTAssertEqual(config.playlists.map(\.name), ["Плейлист"])
        XCTAssertEqual(config.playlists.first?.trackIDs, [track.id])
    }

    func testPlaylistRoundTrip() throws {
        let track = makeTrack()
        let playlist = Playlist(name: "Микс", trackIDs: [track.id], createdAt: Self.fixedDate)
        let data = try ConfigTransfer.encode(kind: .playlist, tracks: [track], playlists: [playlist])

        let config = try ConfigTransfer.decode(data)
        XCTAssertEqual(config.kind, .playlist)
        XCTAssertEqual(config.tracks.count, 1)
        XCTAssertEqual(config.playlists.count, 1)
    }

    func testTracksRoundTrip() throws {
        let data = try ConfigTransfer.encode(kind: .tracks, tracks: [makeTrack()], playlists: [])
        let config = try ConfigTransfer.decode(data)

        XCTAssertEqual(config.kind, .tracks)
        XCTAssertEqual(config.tracks.count, 1)
        XCTAssertTrue(config.playlists.isEmpty)
    }

    func testBareTrackArray() throws {
        let json = """
        [{"id":"11111111-1111-4111-8111-111111111111","title":"T","artist":"A","duration":12.5,
          "sourceURL":"https://example.com/a.mp3","isDirect":true,"addedAt":"2026-12-27T07:08:21Z"}]
        """
        let config = try ConfigTransfer.decode(Data(json.utf8))
        XCTAssertNil(config.kind)                    // plain list → picker path
        XCTAssertEqual(config.tracks.count, 1)
        XCTAssertEqual(config.tracks.first?.title, "T")
        XCTAssertTrue(config.playlists.isEmpty)
    }

    func testInvalidJSONThrows() {
        XCTAssertThrowsError(try ConfigTransfer.decode(Data("not json".utf8))) { error in
            guard case ConfigTransferError.invalidFormat = error else {
                return XCTFail("unexpected error: \(error)")
            }
        }
        XCTAssertThrowsError(try ConfigTransfer.decode(Data("{}".utf8)))
    }

    // MARK: - Date handling

    func testDecodesFractionalAndPlainDates() throws {
        let fractional = """
        {"format":"soundlink","version":1,"exportKind":"tracks","tracks":[
          {"id":"11111111-1111-4111-8111-111111111111","title":"F","sourceURL":"https://example.com/f.mp3",
           "addedAt":"2026-12-27T07:08:21.352Z","isDirect":true}],"playlists":[]}
        """
        let plain = """
        {"format":"soundlink","version":1,"exportKind":"tracks","tracks":[
          {"id":"11111111-1111-4111-8111-111111111111","title":"P","sourceURL":"https://example.com/p.mp3",
           "addedAt":"2026-12-27T07:08:21Z","isDirect":true}],"playlists":[]}
        """
        let a = try ConfigTransfer.decode(Data(fractional.utf8))
        let b = try ConfigTransfer.decode(Data(plain.utf8))

        XCTAssertEqual(a.tracks.first?.addedAt.timeIntervalSince1970 ?? 0,
                       RoomJSON.fractional.date(from: "2026-12-27T07:08:21.352Z")!.timeIntervalSince1970,
                       accuracy: 0.0005)
        XCTAssertEqual(b.tracks.first?.addedAt, Self.fixedDate)
    }

    func testDecodeWithoutExportKindIsLibrary() throws {
        let json = """
        {"version":1,"tracks":[],"playlists":[{"id":"22222222-2222-4222-8222-222222222222","name":"P","trackIDs":[],"createdAt":"2026-12-27T07:08:21Z"}]}
        """
        let config = try ConfigTransfer.decode(Data(json.utf8))
        XCTAssertEqual(config.kind, .library)
        XCTAssertEqual(config.playlists.count, 1)
    }

    func testEncodeIsPrettyPrintedAndUsesLinkFormat() throws {
        let data = try ConfigTransfer.encode(kind: .tracks, tracks: [makeTrack()], playlists: [])
        let text = String(decoding: data, as: UTF8.self)
        XCTAssertTrue(text.contains("\"format\" : \"soundlink\""))
        XCTAssertTrue(text.contains("\"exportKind\" : \"tracks\""))
        XCTAssertTrue(text.contains("https://example.com/a.mp3"))   // slashes are not escaped
    }
}
