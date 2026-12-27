import AVFoundation
import CoreAudio
import Foundation
import Observation

/// One selectable audio input on the Mac (built-in mic, USB interface, virtual
/// loopback device such as BlackHole/Loopback, …).
struct AudioInputSource: Identifiable, Hashable, Sendable {
    let id: String   // CoreAudio/AVCapture unique id
    let name: String
}

/// Captures an audio input device with AVAudioEngine, encodes it to ADTS AAC
/// (what the server relays) and reports a live level for the UI.
@MainActor
final class AudioCapture {
    enum CaptureError: LocalizedError {
        case permissionDenied
        case noInput
        case encoderUnavailable
        case failed(String)

        var errorDescription: String? {
            switch self {
            case .permissionDenied:
                return "Нет доступа к микрофону. Разрешите его в «Системные настройки → Конфиденциальность → Микрофон»"
            case .noInput:
                return "Не найден аудиовход. Подключите микрофон или виртуальное устройство"
            case .encoderUnavailable:
                return "Не удалось включить AAC-кодирование аудиопотока"
            case .failed(let text):
                return "Захват звука не запустился: \(text)"
            }
        }
    }

    private(set) var isRunning = false
    private(set) var level: Float = 0
    /// When enabled the captured input is also played through the local output
    /// so the broadcaster can verify the source.
    private(set) var isMonitoring = false

    /// Encoded ADTS AAC chunks (main actor).
    var onData: ((Data) -> Void)?
    var onLevel: ((Float) -> Void)?
    var onError: ((String) -> Void)?

    private var engine: AVAudioEngine?
    private var encoder: AACEncoder?
    /// Default input device before the broadcast; restored only when capture is
    /// stopped for good, not on every source switch (Bluetooth profile changes
    /// are slow and rapid changes break AVAudioEngine).
    private var originalInput: AudioDeviceID?
    private var smoothedLevel: Float = 0
    /// Monotonic session id; callbacks from an older session are dropped.
    private var generation = 0
    /// Count of rendered buffers for the current process lifetime; used to
    /// detect a "successfully started" engine that never feeds the tap.
    private var bufferCount = 0

    static func availableSources() -> [AudioInputSource] {
        let session = AVCaptureDevice.DiscoverySession(
            deviceTypes: [.microphone],
            mediaType: .audio,
            position: .unspecified
        )
        return session.devices
            .map { AudioInputSource(id: $0.uniqueID, name: $0.localizedName) }
            .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    static func requestPermission() async -> Bool {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            return true
        case .notDetermined:
            return await AVCaptureDevice.requestAccess(for: .audio)
        default:
            return false
        }
    }

    /// Starts capture on `sourceID` (nil keeps the system default input).
    func start(sourceID: String?) async throws {
        generation &+= 1
        let token = generation
        guard await Self.requestPermission() else { throw CaptureError.permissionDenied }
        // A newer start/stop superseded this request while permission was shown.
        guard token == generation else { return }

        if originalInput == nil { originalInput = Self.defaultInputDevice() }
        // Tear the old engine down without restoring the global default: rapid
        // source switches must perform a single clean device change.
        stopEngine()

        if let sourceID {
            guard let device = Self.deviceID(forUID: sourceID) else {
                restoreOriginalInput()
                throw CaptureError.failed("Выбранный аудиоисточник недоступен")
            }
            debugLog("start source=\(sourceID) device=\(device) current=\(Self.defaultInputDevice() ?? 0)")
            if device != Self.defaultInputDevice() {
                guard Self.setDefaultInput(device), Self.defaultInputDevice() == device else {
                    restoreOriginalInput()
                    throw CaptureError.failed("Не удалось переключить аудиоисточник")
                }
                // CoreAudio/Bluetooth needs a moment to switch profiles and
                // expose the new input format; starting immediately can fail.
                try? await Task.sleep(nanoseconds: 600_000_000)
                guard token == generation else { return }
            }
        }

        var lastFailure: Error?
        for _ in 0..<6 {
            guard token == generation else { return }
            let baseline = bufferCount
            do {
                try startEngine(token: token)
            } catch {
                lastFailure = error
                stopEngine()
                try? await Task.sleep(nanoseconds: 300_000_000)
                continue
            }
            // Some device switches start AVAudioEngine successfully but never
            // deliver buffers (AirPods HFP → built-in mic is a common case).
            // Verify real audio and rebuild the engine if it is silent.
            var gotAudio = false
            for _ in 0..<5 {
                try? await Task.sleep(nanoseconds: 250_000_000)
                guard token == generation else { return }
                if bufferCount != baseline {
                    gotAudio = true
                    break
                }
            }
            debugLog("buffers=\(bufferCount) baseline=\(baseline) gotAudio=\(gotAudio)")
            if gotAudio { return }
            lastFailure = CaptureError.failed("аудиоисточник не передаёт звук")
            stopEngine()
            try? await Task.sleep(nanoseconds: 300_000_000)
        }
        restoreOriginalInput()
        throw CaptureError.failed(lastFailure?.localizedDescription ?? "не удалось запустить аудиовход")
    }

    private func startEngine(token: Int) throws {
        let engine = AVAudioEngine()
        let input = engine.inputNode
        var format = input.inputFormat(forBus: 0)
        if format.channelCount == 0 || format.sampleRate == 0 {
            format = input.outputFormat(forBus: 0)
        }
        guard format.channelCount > 0, format.sampleRate > 0 else {
            throw CaptureError.noInput
        }
        debugLog("engine format=\(format)")
        guard let encoder = AACEncoder(inputFormat: format) else {
            throw CaptureError.encoderUnavailable
        }
        self.encoder = encoder

        // The encoder is captured strongly: an in-flight render callback must
        // never touch an encoder released by a concurrent source switch.
        input.installTap(onBus: 0, bufferSize: 4096, format: format) { [weak self, encoder] buffer, _ in
            guard buffer.frameLength > 0 else { return }
            let level = Self.level(of: buffer)
            let encoded = encoder.encode(buffer)
            DispatchQueue.main.async {
                guard let self, self.generation == token else { return }
                self.bufferCount &+= 1
                self.publish(level: level, data: encoded)
            }
        }

        // Input is always wired to the mixer; monitoring only changes its
        // volume, so toggling never rebuilds the audio graph mid-stream.
        let mixer = engine.mainMixerNode
        engine.connect(input, to: mixer, format: format)
        mixer.outputVolume = isMonitoring ? 0.9 : 0

        engine.prepare()
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            self.encoder = nil
            throw CaptureError.failed(error.localizedDescription)
        }
        self.engine = engine
        isRunning = true
        debugLog("engine started")
    }

    func stop() {
        generation &+= 1
        stopEngine()
        restoreOriginalInput()
    }

    /// Puts the previously selected system input back if a broadcast switched
    /// it and never restored it (e.g. the process is terminating). Safe to call
    /// when capture never changed the device.
    func restoreOriginalInputIfNeeded() {
        restoreOriginalInput()
    }

    /// Enables/disables local monitoring of the captured input.
    func setMonitoring(_ enabled: Bool) {
        isMonitoring = enabled
        engine?.mainMixerNode.outputVolume = enabled ? 0.9 : 0
    }

    private func stopEngine() {
        if let engine {
            engine.inputNode.removeTap(onBus: 0)
            engine.stop()
        }
        engine = nil
        encoder = nil
        isRunning = false
        smoothedLevel = 0
        level = 0
    }

    private func debugLog(_ text: String) {
        guard ProcessInfo.processInfo.environment["SOUNDLINK_DEBUG_CAPTURE"] == "1" else { return }
        print("[capture] \(text)")
        fflush(stdout)
    }

    private func publish(level: Float, data: Data?) {        smoothedLevel = max(level, smoothedLevel * 0.78)
        self.level = smoothedLevel
        onLevel?(smoothedLevel)
        if let data, !data.isEmpty {
            onData?(data)
        }
    }

    private func restoreOriginalInput() {
        if let originalInput {
            _ = Self.setDefaultInput(originalInput)
            self.originalInput = nil
        }
    }

    // MARK: - CoreAudio device plumbing

    private static let systemObject = AudioObjectID(kAudioObjectSystemObject)

    private static func defaultInputDevice() -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var device = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let status = AudioObjectGetPropertyData(systemObject, &address, 0, nil, &size, &device)
        return status == noErr && device != 0 ? device : nil
    }

    private static func deviceID(forUID uid: String) -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var device = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        var cfUID = uid as CFString
        let status = withUnsafeMutablePointer(to: &cfUID) { pointer in
            AudioObjectGetPropertyData(systemObject, &address, UInt32(MemoryLayout<CFString>.size), pointer, &size, &device)
        }
        return status == noErr && device != 0 ? device : nil
    }

    private static func setDefaultInput(_ device: AudioDeviceID) -> Bool {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var value = device
        let size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let status = AudioObjectSetPropertyData(systemObject, &address, 0, nil, size, &value)
        return status == noErr
    }

    // MARK: - Level

    private static func level(of buffer: AVAudioPCMBuffer) -> Float {
        guard let channels = buffer.floatChannelData, buffer.frameLength > 0 else { return 0 }
        let frames = Int(buffer.frameLength)
        let strideCount = max(frames / 512, 1)
        var sum: Float = 0
        var peak: Float = 0
        var sampled = 0
        let data = channels[0]
        var i = 0
        while i < frames {
            let sample = abs(data[i])
            sum += sample * sample
            peak = max(peak, sample)
            sampled += 1
            i += strideCount
        }
        guard sampled > 0 else { return 0 }
        let rms = sqrt(sum / Float(sampled))
        return min(max(rms * 4.5, peak * 0.9), 1)
    }
}

/// PCM → AAC (ADTS) encoder. Calls are serialised by the audio tap's thread;
/// each call returns one or more self-contained ADTS frames ready to relay.
final class AACEncoder {
    private static let sampleRates: [Double] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350]

    private let inputFormat: AVAudioFormat
    private let outputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    private let frequencyIndex: Int
    private let channelConfig: Int

    init?(inputFormat: AVAudioFormat) {
        guard let output = AVAudioFormat(settings: [
            AVFormatIDKey: kAudioFormatMPEG4AAC,
            AVSampleRateKey: 44100.0,
            AVNumberOfChannelsKey: 2,
            AVEncoderBitRateKey: 128_000,
            AVEncoderAudioQualityKey: AVAudioQuality.high.rawValue,
        ]),
        let conv = AVAudioConverter(from: inputFormat, to: output) else { return nil }
        conv.bitRate = 128_000
        self.inputFormat = inputFormat
        self.outputFormat = output
        self.converter = conv
        let rate = output.sampleRate
        self.frequencyIndex = Self.sampleRates.firstIndex(where: { abs($0 - rate) < 1 }) ?? 4
        self.channelConfig = max(1, min(Int(output.channelCount), 7))
    }

    func encode(_ buffer: AVAudioPCMBuffer) -> Data? {
        let ratio = outputFormat.sampleRate / max(inputFormat.sampleRate, 1)
        let frames = Double(buffer.frameLength) * ratio
        let capacity = AVAudioPacketCount(max(2, Int(frames / 1024.0) + 2))
        let output = AVAudioCompressedBuffer(format: outputFormat, packetCapacity: capacity, maximumPacketSize: 4096)

        var supplied = false
        var nsError: NSError?
        let status = converter.convert(to: output, error: &nsError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return buffer
        }
        if status == .error || output.packetCount == 0 {
            return nil
        }

        let packetCount = Int(output.packetCount)
        let byteLength = Int(output.byteLength)
        guard byteLength > 0 else { return nil }

        var data = Data(capacity: byteLength + packetCount * 7)
        if let descriptions = output.packetDescriptions {
            for index in 0..<packetCount {
                let description = descriptions[index]
                let start = Int(description.mStartOffset)
                let length = Int(description.mDataByteSize)
                guard start >= 0, length > 0, start + length <= byteLength else { continue }
                appendFrame(to: &data, payload: output.data.advanced(by: start), length: length)
            }
        } else {
            appendFrame(to: &data, payload: output.data, length: byteLength)
        }
        return data.isEmpty ? nil : data
    }

    /// Builds the 7-byte ADTS header in front of one raw AAC packet.
    private func appendFrame(to data: inout Data, payload: UnsafeMutableRawPointer, length: Int) {
        let frameLength = length + 7
        var header = [UInt8](repeating: 0, count: 7)
        header[0] = 0xFF
        header[1] = 0xF1 // MPEG-4, layer 0, no CRC
        header[2] = UInt8((1 << 6) | (frequencyIndex << 2) | ((channelConfig >> 2) & 0x01))
        header[3] = UInt8(((channelConfig & 0x03) << 6) | ((frameLength >> 11) & 0x03))
        header[4] = UInt8((frameLength >> 3) & 0xFF)
        header[5] = UInt8(((frameLength & 0x07) << 5) | 0x1F)
        header[6] = 0xFC
        data.append(header, count: 7)
        data.append(payload.assumingMemoryBound(to: UInt8.self), count: length)
    }
}
