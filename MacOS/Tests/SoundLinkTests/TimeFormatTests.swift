import XCTest
@testable import SoundLink

final class TimeFormatTests: XCTestCase {
    // MARK: - clock

    func testClock() {
        XCTAssertEqual(TimeFormat.clock(0), "0:00")
        XCTAssertEqual(TimeFormat.clock(5), "0:05")
        XCTAssertEqual(TimeFormat.clock(65), "1:05")
        XCTAssertEqual(TimeFormat.clock(599), "9:59")
        XCTAssertEqual(TimeFormat.clock(3600), "1:00:00")
        XCTAssertEqual(TimeFormat.clock(3661), "1:01:01")
        XCTAssertEqual(TimeFormat.clock(73_205), "20:20:05")
    }

    func testClockRoundsAndClamps() {
        XCTAssertEqual(TimeFormat.clock(59.6), "1:00")
        XCTAssertEqual(TimeFormat.clock(-3), "0:00")
        XCTAssertEqual(TimeFormat.clock(.nan), "0:00")
        XCTAssertEqual(TimeFormat.clock(.infinity), "0:00")
    }

    // MARK: - total

    func testTotal() {
        XCTAssertEqual(TimeFormat.total(0), "0 мин")
        XCTAssertEqual(TimeFormat.total(-10), "0 мин")
        XCTAssertEqual(TimeFormat.total(30), "1 мин")
        XCTAssertEqual(TimeFormat.total(10), "меньше минуты")   // rounds below one minute
        XCTAssertEqual(TimeFormat.total(60), "1 мин")
        XCTAssertEqual(TimeFormat.total(59 * 60), "59 мин")
        XCTAssertEqual(TimeFormat.total(3600), "1 ч")
        XCTAssertEqual(TimeFormat.total(3660), "1 ч 1 мин")
        XCTAssertEqual(TimeFormat.total(7200), "2 ч")
        XCTAssertEqual(TimeFormat.total(7325), "2 ч 2 мин")
    }

    // MARK: - tracksMeta (Russian plural forms)

    func testTracksMetaRussianPlurals() {
        XCTAssertEqual(TimeFormat.tracksMeta(count: 1, duration: 0), "1 трек · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 2, duration: 0), "2 трека · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 4, duration: 0), "4 трека · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 5, duration: 0), "5 треков · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 11, duration: 0), "11 треков · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 12, duration: 0), "12 треков · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 14, duration: 0), "14 треков · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 21, duration: 0), "21 трек · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 22, duration: 0), "22 трека · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 25, duration: 0), "25 треков · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 101, duration: 0), "101 трек · 0 мин")
        XCTAssertEqual(TimeFormat.tracksMeta(count: 111, duration: 0), "111 треков · 0 мин")
    }

    func testTracksMetaIncludesDuration() {
        XCTAssertEqual(TimeFormat.tracksMeta(count: 3, duration: 600), "3 трека · 10 мин")
    }
}
