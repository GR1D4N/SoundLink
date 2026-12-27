import XCTest
@testable import SoundLink

/// Link parsing: room/stream invites are opaque capability URLs, so every
/// accepted shape (and every rejected one) is part of the public contract.
final class LinkParsingTests: XCTestCase {
    private let id = "AbCdEf012345"       // 12 base62 characters
    private let token = "t0ken-value"

    // MARK: - RoomLink

    func testRoomLinkFragmentToken() {
        let link = RoomLink.parse("https://host.example/r/\(id)#\(token)")
        XCTAssertEqual(link?.serverURL, "https://host.example")
        XCTAssertEqual(link?.roomID, id)
        XCTAssertEqual(link?.guestToken, token)
        XCTAssertEqual(link?.shareURL, "https://host.example/r/\(id)#\(token)")
    }

    func testRoomLinkLegacyFragment() {
        let link = RoomLink.parse("https://host.example/r/\(id)#g=\(token)&h=host-secret")
        XCTAssertEqual(link?.serverURL, "https://host.example")
        XCTAssertEqual(link?.roomID, id)
        XCTAssertEqual(link?.guestToken, token)
    }

    func testRoomLinkQueryToken() {
        let link = RoomLink.parse("https://host.example/r/\(id)?token=\(token)")
        XCTAssertEqual(link?.guestToken, token)
    }

    func testRoomLinkAPIPath() {
        let link = RoomLink.parse("https://host.example/api/v1/rooms/\(id)")
        XCTAssertEqual(link?.serverURL, "https://host.example")
        XCTAssertEqual(link?.roomID, id)
        XCTAssertNil(link?.guestToken)
    }

    func testRoomLinkDeepLink() {
        let raw = "soundlink://join?server=https://host.example:8443&path=/r/\(id)&token=\(token)"
        let link = RoomLink.parse(raw)
        XCTAssertEqual(link?.serverURL, "https://host.example:8443")
        XCTAssertEqual(link?.roomID, id)
        XCTAssertEqual(link?.guestToken, token)
    }

    func testRoomLinkDeepLinkWithoutToken() {
        let raw = "soundlink://join?server=https://host.example&path=/r/\(id)"
        let link = RoomLink.parse(raw)
        XCTAssertEqual(link?.roomID, id)
        XCTAssertNil(link?.guestToken)
    }

    func testRoomLinkKeepsPort() {
        let link = RoomLink.parse("http://127.0.0.1:8090/r/\(id)")
        XCTAssertEqual(link?.serverURL, "http://127.0.0.1:8090")
    }

    func testRoomLinkRejectsBadIDs() {
        XCTAssertNil(RoomLink.parse("https://host.example/r/AbCdEf01234"))       // 11 chars
        XCTAssertNil(RoomLink.parse("https://host.example/r/AbCdEf0123456"))     // 13 chars
        XCTAssertNil(RoomLink.parse("https://host.example/r/AbCdEf-12345"))      // bad char
        XCTAssertNil(RoomLink.parse("https://host.example/r/"))                  // no id
        XCTAssertNil(RoomLink.parse(""))
        XCTAssertNil(RoomLink.parse("ftp://host.example/r/\(id)"))
        XCTAssertNil(RoomLink.parse("soundlink://join?server=https://host.example&path=/r/short"))
    }

    func testRoomLinkGuestTokenExtraction() {
        XCTAssertEqual(
            RoomLink.guestToken(fromShareURL: "https://host.example/r/\(id)#\(token)"),
            token
        )
        XCTAssertNil(RoomLink.guestToken(fromShareURL: "https://host.example/r/\(id)"))
    }

    // MARK: - StreamLink

    func testStreamLinkFragmentToken() {
        let link = StreamLink.parse("https://host.example/s/\(id)#\(token)")
        XCTAssertEqual(link?.serverURL, "https://host.example")
        XCTAssertEqual(link?.streamID, id)
        XCTAssertEqual(link?.guestToken, token)
        XCTAssertEqual(link?.universal, false)
        XCTAssertEqual(link?.shareURL, "https://host.example/s/\(id)#\(token)")
    }

    func testStreamLinkUniversal() {
        let link = StreamLink.parse("https://host.example/j/\(id)")
        XCTAssertEqual(link?.streamID, id)
        XCTAssertNil(link?.guestToken)
        XCTAssertEqual(link?.universal, true)
    }

    func testStreamLinkAPIPathAndPort() {
        let link = StreamLink.parse("http://127.0.0.1:8090/api/v1/streams/\(id)?token=\(token)")
        XCTAssertEqual(link?.serverURL, "http://127.0.0.1:8090")
        XCTAssertEqual(link?.streamID, id)
        XCTAssertEqual(link?.guestToken, token)
    }

    func testStreamLinkDeepLink() {
        let raw = "soundlink://join?server=wss://host.example&path=/s/\(id)&token=\(token)"
        let link = StreamLink.parse(raw)
        XCTAssertEqual(link?.serverURL, "https://host.example")
        XCTAssertEqual(link?.streamID, id)
        XCTAssertEqual(link?.guestToken, token)
        XCTAssertEqual(link?.universal, false)
    }

    func testStreamLinkDeepLinkUniversal() {
        let raw = "soundlink://join?server=https://host.example:8443&path=/j/\(id)"
        let link = StreamLink.parse(raw)
        XCTAssertEqual(link?.serverURL, "https://host.example:8443")
        XCTAssertEqual(link?.streamID, id)
        XCTAssertEqual(link?.universal, true)
    }

    func testStreamLinkRejectsBadIDs() {
        XCTAssertNil(StreamLink.parse("https://host.example/s/AbCdEf01234"))
        XCTAssertNil(StreamLink.parse("https://host.example/s/AbCdEf-12345"))
        XCTAssertNil(StreamLink.parse("https://host.example/j/"))
        XCTAssertNil(StreamLink.parse(""))
    }

    // MARK: - ServerAddress

    func testLocalAddressesMayUseHTTP() {
        XCTAssertEqual(ServerAddress.normalizeServer("localhost:8090"), "http://localhost:8090")
        XCTAssertEqual(ServerAddress.normalizeServer("127.0.0.1"), "http://127.0.0.1")
        XCTAssertEqual(ServerAddress.normalizeServer("10.1.2.3:9000"), "http://10.1.2.3:9000")
        XCTAssertEqual(ServerAddress.normalizeServer("172.16.0.5"), "http://172.16.0.5")
        XCTAssertEqual(ServerAddress.normalizeServer("172.31.255.1"), "http://172.31.255.1")
        XCTAssertEqual(ServerAddress.normalizeServer("192.168.1.20"), "http://192.168.1.20")
        XCTAssertEqual(ServerAddress.normalizeServer("mac-mini.local"), "http://mac-mini.local")
        XCTAssertEqual(ServerAddress.normalizeServer("http://127.0.0.1:8090"), "http://127.0.0.1:8090")
    }

    func testPublicHostsRequireHTTPS() {
        XCTAssertNil(ServerAddress.normalizeServer("http://example.com"))
        XCTAssertNil(ServerAddress.normalizeServer("http://172.32.0.1"))
        XCTAssertEqual(ServerAddress.normalizeServer("example.com"), "https://example.com")
        XCTAssertEqual(ServerAddress.normalizeServer("172.32.0.1"), "https://172.32.0.1")
        XCTAssertEqual(ServerAddress.normalizeServer("https://example.com/path"), "https://example.com")
    }

    func testWebSocketSchemesMapToHTTP() {
        XCTAssertEqual(ServerAddress.normalizeServer("wss://example.com"), "https://example.com")
        XCTAssertEqual(ServerAddress.normalizeServer("ws://127.0.0.1:8090"), "http://127.0.0.1:8090")
        XCTAssertNil(ServerAddress.normalizeServer("ws://example.com"))
    }

    func testIPv6BracketsArePreserved() {
        XCTAssertEqual(ServerAddress.normalizeServer("[::1]:8090"), "http://[::1]:8090")
        XCTAssertEqual(ServerAddress.normalizeServer("https://[2001:db8::1]:8443"), "https://[2001:db8::1]:8443")
        XCTAssertNil(ServerAddress.normalizeServer("http://[2001:db8::1]"))
    }

    func testEmptyAndGarbageRejected() {
        XCTAssertNil(ServerAddress.normalizeServer(""))
        XCTAssertNil(ServerAddress.normalizeServer("   "))
        XCTAssertNil(ServerAddress.normalizeServer("ftp://example.com"))
    }
}
