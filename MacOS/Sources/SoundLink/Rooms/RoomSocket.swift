import Foundation

/// A single WebSocket connection to a room's realtime channel. Owns its
/// URLSession task, delivers decoded messages on the main actor and reports
/// connection state changes so RoomsStore can drive the reconnect loop.
@MainActor
final class RoomSocket: NSObject, URLSessionWebSocketDelegate {
    enum State: Equatable {
        case connecting
        case connected
        case disconnected(reason: String?)
    }

    private let room: SavedRoom
    private var task: URLSessionWebSocketTask?
    private var session: URLSession?
    private var stopped = false

    var onMessage: ((RoomSocketMessage) -> Void)?
    var onStateChange: ((State) -> Void)?

    init(room: SavedRoom) {
        self.room = room
    }

    func start() {
        stopped = false
        guard let ws = Self.wsURL(base: room.base, roomID: room.id, token: room.tokenForControl) else {
            onStateChange?(.disconnected(reason: "Некорректный адрес сервера"))
            return
        }
        let cfg = URLSessionConfiguration.default
        // WebSocket handshake timeout; long-lived receives are not bounded by
        // this (the server pings, and RoomsStore watches pong liveness).
        cfg.timeoutIntervalForRequest = 10
        session = URLSession(configuration: cfg, delegate: self, delegateQueue: nil)
        let t = session!.webSocketTask(with: ws)
        task = t
        onStateChange?(.connecting)
        t.resume()
        receiveNext()
    }

    func send(_ object: [String: Any]) {
        guard let task, let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        let message = URLSessionWebSocketTask.Message.string(String(data: data, encoding: .utf8) ?? "")
        task.send(message) { [weak self] error in
            if let error, (error as NSError).code != NSURLErrorCancelled {
                Task { @MainActor in self?.fail(error) }
            }
        }
    }

    func finish() {
        stopped = true
        task?.cancel(with: .goingAway, reason: nil)
        session?.invalidateAndCancel()
        task = nil
    }

    private func receiveNext() {
        guard let task, !stopped else { return }
        task.receive { [weak self] result in
            Task { @MainActor in
                guard let self, !self.stopped else { return }
                switch result {
                case .success(let message):
                    switch message {
                    case .string(let text):
                        if let data = text.data(using: .utf8), let decoded = RoomSocketMessage(json: data) {
                            self.onMessage?(decoded)
                        }
                    case .data(let data):
                        if let decoded = RoomSocketMessage(json: data) {
                            self.onMessage?(decoded)
                        }
                    @unknown default:
                        break
                    }
                    self.receiveNext()
                case .failure(let error):
                    self.fail(error)
                }
            }
        }
    }

    private func fail(_ error: Error) {
        guard !stopped else { return }
        stopped = true
        task?.cancel()
        session?.finishTasksAndInvalidate()
        task = nil
        let text: String?
        let ns = error as NSError
        if ns.code == NSURLErrorCancelled {
            text = nil
        } else if ns.code == NSURLErrorCannotConnectToHost || ns.code == NSURLErrorNotConnectedToInternet || ns.domain == NSURLErrorDomain {
            text = "Нет связи с сервером — переподключаемся…"
        } else {
            text = error.localizedDescription
        }
        onStateChange?(.disconnected(reason: text))
    }

    // URLSessionWebSocketDelegate

    nonisolated func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocol: String?) {
        Task { @MainActor in
            guard !self.stopped else { return }
            self.onStateChange?(.connected)
        }
    }

    nonisolated func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error else { return }
        Task { @MainActor in self.fail(error) }
    }

    private static func wsURL(base: String, roomID: String, token: String) -> URL? {
        guard var comps = URLComponents(string: base + "/api/v1/rooms/\(roomID)/ws") else { return nil }
        let scheme = comps.scheme?.lowercased()
        if scheme == "https" { comps.scheme = "wss" }
        if scheme == "http" { comps.scheme = "ws" }
        comps.queryItems = [URLQueryItem(name: "token", value: token)]
        return comps.url
    }
}
