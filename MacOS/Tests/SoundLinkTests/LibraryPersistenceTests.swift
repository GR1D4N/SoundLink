import XCTest
@testable import SoundLink

final class LibraryPersistenceTests: XCTestCase {
    private var tempDir: URL!

    override func setUpWithError() throws {
        tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SoundLinkTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        if let tempDir { try? FileManager.default.removeItem(at: tempDir) }
        tempDir = nil
    }

    // MARK: - canonicalLinkKey

    func testCanonicalKeyUnifiesYouTubeShapes() {
        XCTAssertEqual(
            LibraryPersistence.canonicalLinkKey("https://youtu.be/XyZ_123"),
            "youtube:XyZ_123"
        )
        XCTAssertEqual(
            LibraryPersistence.canonicalLinkKey("https://www.youtube.com/watch?v=XyZ_123&si=tracking"),
            "youtube:XyZ_123"
        )
        XCTAssertEqual(
            LibraryPersistence.canonicalLinkKey("https://music.youtube.com/shorts/XyZ_123/"),
            "youtube:XyZ_123"
        )
        XCTAssertEqual(LibraryStore.canonicalLinkKey("https://youtu.be/XyZ_123"), "youtube:XyZ_123")
    }

    func testCanonicalKeyUnifiesVKHosts() {
        let expected = LibraryPersistence.canonicalLinkKey("https://vk.com/audio1_2")
        XCTAssertEqual(expected, "vk:audio1_2")
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://vk.ru/audio1_2"), expected)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://m.vk.com/audio1_2"), expected)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://vkontakte.ru/audio1_2"), expected)
    }

    func testCanonicalKeyDropsTrackingAndDecorations() {
        let plain = LibraryPersistence.canonicalLinkKey("https://example.com/a/b")
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://example.com/a/b/"), plain)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://www.example.com/a/b"), plain)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("HTTPS://EXAMPLE.COM/a/b"), plain)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://example.com/a/b#fragment"), plain)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://example.com/a/b?utm_source=x&utm_medium=y"), plain)
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("https://example.com/a/b?si=share-token"), plain)
    }

    func testCanonicalKeyKeepsMeaningfulQuery() {
        let a = LibraryPersistence.canonicalLinkKey("https://example.com/track?id=1")
        let b = LibraryPersistence.canonicalLinkKey("https://example.com/track?id=2")
        XCTAssertNotEqual(a, b)
    }

    func testCanonicalKeyLocalPaths() {
        let path = LibraryPersistence.canonicalLinkKey("/tmp/a.mp3")
        XCTAssertEqual(path, "file:/tmp/a.mp3")
        XCTAssertEqual(LibraryPersistence.canonicalLinkKey("file:///tmp/a.mp3"), path)
        XCTAssertNotEqual(LibraryPersistence.canonicalLinkKey("/tmp/b.mp3"), path)
    }

    // MARK: - sanitize

    func testSanitizeMergesDuplicatesAndRemapsPlaylists() {
        let firstID = UUID(uuidString: "11111111-1111-4111-8111-111111111111")!
        let secondID = UUID(uuidString: "22222222-2222-4222-8222-222222222222")!
        let missingID = UUID(uuidString: "33333333-3333-4333-8333-333333333333")!

        let first = Track(id: firstID, title: "Song", sourceURL: "https://youtu.be/abc")
        let duplicate = Track(
            id: secondID,
            title: "Song",
            artist: "Artist",
            duration: 100,
            sourceURL: "https://www.youtube.com/watch?v=abc&si=share"
        )
        let playlist = Playlist(name: "Микс", trackIDs: [firstID, secondID, firstID, missingID])

        let result = LibraryPersistence.sanitize(Library(tracks: [first, duplicate], playlists: [playlist]))

        XCTAssertEqual(result.library.tracks.count, 1)
        XCTAssertEqual(result.library.tracks.first?.id, firstID)
        XCTAssertEqual(result.library.tracks.first?.artist, "Artist")     // missing metadata is filled in
        XCTAssertEqual(result.library.tracks.first?.duration, 100)
        // Second reference remaps to the kept track, repeats and dangling IDs are dropped.
        XCTAssertEqual(result.library.playlists.first?.trackIDs, [firstID])
        XCTAssertTrue(result.changed)
        XCTAssertEqual(result.missingLocal, 0)
    }

    func testSanitizeRemovesMissingLocalFiles() throws {
        let present = tempDir.appendingPathComponent("present.mp3")
        try Data("audio".utf8).write(to: present)
        let missing = tempDir.appendingPathComponent("missing.mp3")

        let good = Track(title: "Present", sourceURL: present.path, source: "Local")
        let gone = Track(title: "Gone", sourceURL: missing.path, source: "Local")
        // Tagged Local but the path is unparseable: treated as broken, not remote.
        let broken = Track(title: "Broken", sourceURL: "not-a-path", source: "Local")

        let result = LibraryPersistence.sanitize(Library(tracks: [good, gone, broken]))

        XCTAssertEqual(result.library.tracks.map(\.id), [good.id])
        XCTAssertEqual(result.missingLocal, 2)
        XCTAssertTrue(result.changed)
    }

    func testSanitizeClearsRedundantStreamURLForDirectTracks() {
        let track = Track(
            title: "Direct",
            sourceURL: "https://example.com/a.mp3",
            streamURL: "https://example.com/a.mp3",
            isDirect: true
        )
        let result = LibraryPersistence.sanitize(Library(tracks: [track]))

        XCTAssertNil(result.library.tracks.first?.streamURL)
        XCTAssertTrue(result.changed)
    }

    func testSanitizeLeavesCleanLibraryUntouched() {
        let track = Track(title: "T", sourceURL: "https://example.com/a.mp3")
        let playlist = Playlist(name: "P", trackIDs: [track.id])
        let input = Library(tracks: [track], playlists: [playlist])

        let result = LibraryPersistence.sanitize(input)

        XCTAssertEqual(result.library.tracks, input.tracks)
        XCTAssertEqual(result.library.playlists, input.playlists)
        XCTAssertFalse(result.changed)
        XCTAssertEqual(result.missingLocal, 0)
        // Idempotent: sanitizing the repaired library is a no-op.
        XCTAssertFalse(LibraryPersistence.sanitize(result.library).changed)
    }

    // MARK: - load / write

    func testWriteThenLoadRoundTrip() throws {
        let date = RoomJSON.fractional.date(from: "2026-12-27T07:08:21.352Z")!
        let track = Track(
            title: "T",
            artist: "A",
            duration: 12.5,
            sourceURL: "https://example.com/a.mp3",
            streamURL: "https://cdn.example.com/a.mp3",
            source: "Direct",
            addedAt: date
        )
        let playlist = Playlist(name: "P", trackIDs: [track.id], createdAt: date)
        let library = Library(tracks: [track], playlists: [playlist])
        let url = tempDir.appendingPathComponent("library.json")

        LibraryPersistence.write(library, to: url)
        let loaded = LibraryPersistence.load(from: url)

        XCTAssertTrue(loaded.didLoad)
        XCTAssertFalse(loaded.changed)
        XCTAssertEqual(loaded.missingLocal, 0)
        XCTAssertEqual(loaded.library.tracks, [track])
        XCTAssertEqual(loaded.library.playlists, [playlist])
    }

    func testLoadMissingFileIsNotAnError() {
        let loaded = LibraryPersistence.load(from: tempDir.appendingPathComponent("absent.json"))
        XCTAssertFalse(loaded.didLoad)
        XCTAssertTrue(loaded.library.tracks.isEmpty)
    }

    func testLoadRepairsAndReportsMissingLocalFiles() throws {
        let date = RoomJSON.fractional.date(from: "2026-12-27T07:08:21.352Z")!
        let missing = tempDir.appendingPathComponent("gone.mp3").path
        let track = Track(title: "Gone", sourceURL: missing, source: "Local", addedAt: date)
        let url = tempDir.appendingPathComponent("library.json")
        LibraryPersistence.write(Library(tracks: [track]), to: url)

        let loaded = LibraryPersistence.load(from: url)

        XCTAssertTrue(loaded.didLoad)
        XCTAssertTrue(loaded.changed)
        XCTAssertEqual(loaded.missingLocal, 1)
        XCTAssertTrue(loaded.library.tracks.isEmpty)
    }
}
