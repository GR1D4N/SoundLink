import AVFoundation
import Foundation

/// Turns AVFoundation / CoreMedia / URL loading errors into short, actionable Russian
/// messages and classifies whether a fresh stream URL can fix the problem.
enum PlaybackErrorDescriber {
    struct Info {
        let message: String
        let httpStatus: Int?
        /// True when re-resolving the stream URL (YouTube/VK) or retrying the request may help.
        let isRetryable: Bool
    }

    static func isYouTubeTrack(_ track: Track) -> Bool {
        let source = (track.source ?? "").lowercased()
        if source.contains("youtube") { return true }
        guard let host = URL(string: track.sourceURL)?.host?.lowercased() else { return false }
        return host.contains("youtube.com") || host.contains("youtu.be")
    }

    static func isVKTrack(_ track: Track) -> Bool {
        if let page = URL(string: track.sourceURL), VKMusic.isVKTrackLink(page) { return true }
        return (track.source ?? "").lowercased().contains("vk")
    }

    static func describe(error: Error?, item: AVPlayerItem? = nil, track: Track? = nil) -> Info {
        if let extract = error as? ExtractError {
            return Info(message: extract.errorDescription ?? "Не удалось получить поток", httpStatus: nil, isRetryable: false)
        }
        if let vkError = error as? VKError {
            return Info(message: vkError.errorDescription ?? "Не удалось получить поток VK Музыки", httpStatus: nil, isRetryable: false)
        }

        let root = error as NSError?
        let chain = errorChain(root)
        let youtube = track.map(isYouTubeTrack) ?? false
        let vk = track.map(isVKTrack) ?? false
        let remote = youtube || vk
        let status = httpStatus(in: chain, item: item)

        if let status {
            let retryable = (status == 403) || status == 408 || status == 429 || (500...599).contains(status)
            if status == 403 {
                if youtube {
                    return Info(
                        message: "YouTube отклонил поток (HTTP 403). Ссылка на поток устарела — запустите трек ещё раз; если повторяется, обновите yt-dlp: brew upgrade yt-dlp.",
                        httpStatus: status,
                        isRetryable: true
                    )
                }
                if vk {
                    return Info(
                        message: "VK Музыка отклонила поток (HTTP 403). Ссылка на поток устарела — запустите трек ещё раз.",
                        httpStatus: status,
                        isRetryable: true
                    )
                }
                return Info(
                    message: "Сервер отклонил доступ к потоку (HTTP 403). Ссылка могла устареть или доступ ограничен.",
                    httpStatus: status,
                    isRetryable: remote
                )
            }
            if status == 404 || status == 410 {
                return Info(
                    message: "Поток не найден на сервере (HTTP \(status)). Возможно, трек удалён или ссылка изменилась.",
                    httpStatus: status,
                    isRetryable: false
                )
            }
            if status == 401 {
                return Info(
                    message: "Сервер требует авторизацию для доступа к потоку (HTTP 401).",
                    httpStatus: status,
                    isRetryable: false
                )
            }
            if status == 429 {
                return Info(
                    message: "Сервер временно ограничил загрузку (HTTP 429). Попробуйте позже.",
                    httpStatus: status,
                    isRetryable: remote
                )
            }
            if (500...599).contains(status) {
                return Info(
                    message: "Сервер источника временно недоступен (HTTP \(status)). Попробуйте позже.",
                    httpStatus: status,
                    isRetryable: remote
                )
            }
            if (400...499).contains(status) {
                return Info(
                    message: "Сервер отклонил запрос потока (HTTP \(status)).",
                    httpStatus: status,
                    isRetryable: retryable && remote
                )
            }
        }

        // AVFoundation errors.
        if let av = chain.first(where: { $0.domain == AVFoundationErrorDomain }) {
            switch av.code {
            case -11828, -11864, -11829, -11853, -11821, -11855, -11822:
                let base = "Формат аудиопотока не поддерживается или поток повреждён."
                return Info(
                    message: youtube ? base + " YouTube мог изменить формат — обновите yt-dlp: brew upgrade yt-dlp." : base,
                    httpStatus: status,
                    isRetryable: false
                )
            case -11831, -11835, -11836:
                return Info(message: "Поток защищён или недоступен для воспроизведения.", httpStatus: status, isRetryable: false)
            case -11863, -11867:
                return Info(message: "Трек больше недоступен на источнике.", httpStatus: status, isRetryable: false)
            case -11849:
                if youtube {
                    return Info(
                        message: "YouTube не отдал данные потока. Ссылка могла устареть — запустите трек ещё раз; если повторяется, обновите yt-dlp: brew upgrade yt-dlp.",
                        httpStatus: status,
                        isRetryable: true
                    )
                }
                if vk {
                    return Info(
                        message: "VK Музыка не отдала данные потока. Ссылка могла устареть — запустите трек ещё раз.",
                        httpStatus: status,
                        isRetryable: true
                    )
                }
                return Info(
                    message: "Не удалось загрузить данные потока. Ссылка могла устареть или сервер ограничил доступ — проверьте подключение и запустите трек ещё раз.",
                    httpStatus: status,
                    isRetryable: remote
                )
            case -11850:
                return Info(message: "Сервер источника настроен неправильно и не отдаёт поток.", httpStatus: status, isRetryable: remote)
            case -11847, -11878:
                return Info(message: "Воспроизведение было прервано. Попробуйте снова.", httpStatus: status, isRetryable: remote)
            case -11819:
                return Info(message: "Системные медиасервисы были перезапущены. Попробуйте снова.", httpStatus: status, isRetryable: remote)
            default:
                break
            }
        }

        // URL loading errors (network, timeouts, TLS).
        if let urlError = chain.first(where: { $0.domain == NSURLErrorDomain }) {
            switch urlError.code {
            case -1009:
                return Info(message: "Нет подключения к интернету. Проверьте сеть и попробуйте снова.", httpStatus: status, isRetryable: true)
            case -1001:
                return Info(message: "Сервер потока не ответил вовремя. Проверьте интернет и попробуйте снова.", httpStatus: status, isRetryable: true)
            case -1003:
                return Info(message: "Не удалось найти сервер потока. Проверьте подключение к интернету.", httpStatus: status, isRetryable: true)
            case -1004:
                return Info(message: "Не удалось подключиться к серверу потока. Проверьте интернет или доступность трека в вашем регионе.", httpStatus: status, isRetryable: true)
            case -1005:
                return Info(message: "Соединение с сервером потока прервалось. Попробуйте снова.", httpStatus: status, isRetryable: true)
            case -1002:
                return Info(message: "Ссылка на поток имеет неподдерживаемый формат.", httpStatus: status, isRetryable: false)
            case -1011:
                return Info(message: "Сервер потока вернул некорректный ответ. Попробуйте снова.", httpStatus: status, isRetryable: true)
            case -1022:
                return Info(message: "Сервер потока не поддерживает защищённое соединение (ATS).", httpStatus: status, isRetryable: false)
            case -1100:
                return Info(message: "Файл потока не найден.", httpStatus: status, isRetryable: false)
            case -1101:
                return Info(message: "Нет доступа к файлу потока.", httpStatus: status, isRetryable: false)
            case -1102:
                return Info(message: "Файл потока недоступен для чтения.", httpStatus: status, isRetryable: false)
            default:
                break
            }
        }

        if let coreMedia = chain.first(where: { $0.domain == "CoreMediaErrorDomain" }) {
            if coreMedia.code == -12660 || "\(coreMedia.userInfo)".contains("HTTP ") {
                return Info(message: "Сервер отклонил запрос потока. Попробуйте запустить трек ещё раз.", httpStatus: status, isRetryable: remote)
            }
        }

        return Info(message: fallbackMessage(youtube: youtube, vk: vk, track: track), httpStatus: status, isRetryable: remote)
    }

    private static func fallbackMessage(youtube: Bool, vk: Bool, track: Track?) -> String {
        if youtube {
            return "Не удалось воспроизвести поток YouTube. Ссылка могла устареть или YouTube ограничил доступ — запустите трек ещё раз; если повторяется, обновите yt-dlp: brew upgrade yt-dlp."
        }
        if vk {
            return "Не удалось воспроизвести поток VK Музыки. Ссылка могла устареть — запустите трек ещё раз."
        }
        if let track, track.isDirect || LibraryStore.isLocalTrack(track) {
            if LibraryStore.isLocalTrack(track) {
                return "Не удалось воспроизвести локальный файл. Возможно, формат не поддерживается или файл повреждён."
            }
            return "Не удалось воспроизвести поток по ссылке. Проверьте ссылку и подключение к интернету."
        }
        return "Не удалось воспроизвести поток. Проверьте ссылку и подключение к интернету."
    }

    // MARK: - Error chain helpers

    private static func errorChain(_ root: NSError?) -> [NSError] {
        var result: [NSError] = []
        var queue: [NSError] = root.map { [$0] } ?? []
        var seen = Set<ObjectIdentifier>()
        while !queue.isEmpty {
            let error = queue.removeFirst()
            guard seen.insert(ObjectIdentifier(error)).inserted else { continue }
            result.append(error)
            if let underlying = error.userInfo[NSUnderlyingErrorKey] as? NSError {
                queue.append(underlying)
            }
            if let multiple = error.userInfo["NSMultipleUnderlyingErrors"] as? [NSError] {
                queue.append(contentsOf: multiple)
            }
        }
        return result
    }

    private static func httpStatus(in chain: [NSError], item: AVPlayerItem?) -> Int? {
        if let event = item?.errorLog()?.events.last {
            if (100...599).contains(event.errorStatusCode) {
                return event.errorStatusCode
            }
            for text in [event.errorDomain, event.errorComment ?? ""] {
                if let code = httpCode(in: text) { return code }
            }
        }
        for error in chain {
            var texts: [String] = [error.localizedDescription]
            if let description = error.userInfo["NSDescription"] as? String { texts.append(description) }
            if let description = error.userInfo[NSLocalizedDescriptionKey] as? String { texts.append(description) }
            for text in texts {
                if let code = httpCode(in: text) { return code }
            }
        }
        return nil
    }

    private static func httpCode(in text: String) -> Int? {
        guard let regex = try? NSRegularExpression(pattern: #"HTTP\s*(?:error\s*)?(\d{3})"#, options: [.caseInsensitive]) else {
            return nil
        }
        let ns = text as NSString
        guard let match = regex.firstMatch(in: text, range: NSRange(location: 0, length: ns.length)),
              match.numberOfRanges > 1,
              let code = Int(ns.substring(with: match.range(at: 1))),
              (100...599).contains(code) else { return nil }
        return code
    }
}
