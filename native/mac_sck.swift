import ApplicationServices
import Carbon
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit
import VideoToolbox

// ============================================================================
// 1. Hardware Zero-Copy ScreenCaptureKit (NV12) -> VideoToolbox H.264 Streamer
// ============================================================================

private final class LanBridgeMacH264Streamer: NSObject, SCStreamOutput, SCStreamDelegate {
    static let shared = LanBridgeMacH264Streamer()

    private let stateLock = NSLock()
    private let queueLock = NSLock()
    private let captureQueue = DispatchQueue(
        label: "com.lanbridge.sck.h264",
        qos: .userInteractive
    )
    private let timerQueue = DispatchQueue(
        label: "com.lanbridge.sck.pacer",
        qos: .userInteractive
    )

    private var activeStream: SCStream?
    private var vtSession: VTCompressionSession?
    private var pacerTimer: DispatchSourceTimer?

    private var curDisplayId: UInt32 = 0
    private var curW: Int32 = 0
    private var curH: Int32 = 0
    private var curFps: Int32 = 60
    private var curBitrate: Int32 = 0
    private var streamAlive: Bool = false
    private var forceNextIdr: Bool = true

    private var lastPixelBuffer: CVImageBuffer?
    private var lastLiveSampleTime: CFAbsoluteTime = 0
    private var framePtsCounter: Int64 = 0

    private var packetQueue: [Data] = []
    private let packetSem = DispatchSemaphore(value: 0)

    func start(
        displayId: UInt32,
        width: Int32,
        height: Int32,
        fps: Int32,
        bitrate: Int32
    ) -> Int32 {
        let targetW = max(64, width & ~1)
        let targetH = max(64, height & ~1)
        let targetFps = max(15, min(240, fps))
        let targetBitrate = max(800_000, bitrate)

        stateLock.lock()
        defer { stateLock.unlock() }

        if activeStream != nil
            && vtSession != nil
            && streamAlive
            && curDisplayId == displayId
            && curW == targetW
            && curH == targetH
            && curFps == targetFps
            && curBitrate == targetBitrate
        {
            return 1
        }

        stopLocked()

        var shareableContent: SCShareableContent?
        let contentSem = DispatchSemaphore(value: 0)
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, _ in
            shareableContent = content
            contentSem.signal()
        }
        if contentSem.wait(timeout: .now() + 3.0) != .success {
            return 0
        }
        guard let content = shareableContent, !content.displays.isEmpty else {
            return 0
        }

        let chosenDisplay =
            content.displays.first(where: { displayId != 0 && $0.displayID == displayId })
            ?? content.displays.first!

        // Create Apple Silicon / Intel hardware VideoToolbox H.264 encoder (0 B-frames, real-time)
        let encSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true
        ]
        var sessionOpt: VTCompressionSession?
        let vtStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: targetW,
            height: targetH,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: encSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: vtH264OutputCallback,
            refcon: Unmanaged.passUnretained(self).toOpaque(),
            compressionSessionOut: &sessionOpt
        )
        guard vtStatus == noErr, let vt = sessionOpt else {
            return 0
        }

        _ = VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        _ = VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_ProfileLevel,
            value: kVTProfileLevel_H264_Baseline_AutoLevel
        )
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_H264EntropyMode,
            value: kVTH264EntropyMode_CAVLC
        )
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_AverageBitRate,
            value: NSNumber(value: targetBitrate)
        )
        let byteLimit = Int(Double(targetBitrate) / 8.0 * 1.5)
        let rateLimits: [NSNumber] = [NSNumber(value: byteLimit), NSNumber(value: 1)]
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_DataRateLimits,
            value: rateLimits as CFArray
        )
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: targetFps)
        )
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
            value: NSNumber(value: targetFps * 2)
        )
        _ = VTSessionSetProperty(
            vt,
            key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            value: NSNumber(value: 2.0)
        )
        _ = VTCompressionSessionPrepareToEncodeFrames(vt)

        // Configure ScreenCaptureKit GPU NV12 direct output at 60 FPS
        let filter = SCContentFilter(display: chosenDisplay, excludingWindows: [])
        let cfg = SCStreamConfiguration()
        cfg.width = Int(targetW)
        cfg.height = Int(targetH)
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(targetFps))
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.showsCursor = true
        cfg.queueDepth = 4

        let stream = SCStream(filter: filter, configuration: cfg, delegate: self)
        do {
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        } catch {
            VTCompressionSessionInvalidate(vt)
            return 0
        }

        queueLock.lock()
        while packetSem.wait(timeout: .now()) == .success {}
        packetQueue.removeAll(keepingCapacity: true)
        vtSession = vt
        activeStream = stream
        curDisplayId = displayId
        curW = targetW
        curH = targetH
        curFps = targetFps
        curBitrate = targetBitrate
        streamAlive = true
        forceNextIdr = true
        lastPixelBuffer = nil
        lastLiveSampleTime = 0
        framePtsCounter = 0
        queueLock.unlock()

        var startOk = false
        let startSem = DispatchSemaphore(value: 0)
        stream.startCapture { err in
            startOk = (err == nil)
            startSem.signal()
        }
        if startSem.wait(timeout: .now() + 3.5) != .success || !startOk {
            stopLocked()
            return 0
        }

        // 60 Hz keep-alive pacer: when macOS screen is static and SCStream suppresses duplicate
        // frames, emit ultra-tiny (~50B) hardware skip P-frames so WebRTC <video> stays locked at 60 FPS
        let timer = DispatchSource.makeTimerSource(queue: timerQueue)
        let intervalNs = UInt64(1_000_000_000 / Int(targetFps))
        timer.schedule(deadline: .now() + .milliseconds(20), repeating: .nanoseconds(Int(intervalNs)))
        timer.setEventHandler { [weak self] in
            self?.onPacerTick()
        }
        pacerTimer = timer
        timer.resume()

        return 1
    }

    func requestIdr() {
        queueLock.lock()
        forceNextIdr = true
        queueLock.unlock()
    }

    func stop() {
        stateLock.lock()
        stopLocked()
        stateLock.unlock()
    }

    private func stopLocked() {
        queueLock.lock()
        streamAlive = false
        lastPixelBuffer = nil
        packetQueue.removeAll()
        queueLock.unlock()
        // Wake any blocked pop call
        packetSem.signal()

        if let t = pacerTimer {
            pacerTimer = nil
            t.cancel()
        }

        if let s = activeStream {
            activeStream = nil
            let stopSem = DispatchSemaphore(value: 0)
            s.stopCapture { _ in
                stopSem.signal()
            }
            _ = stopSem.wait(timeout: .now() + 1.0)
        }

        if let vt = vtSession {
            vtSession = nil
            VTCompressionSessionInvalidate(vt)
        }
    }

    private func onPacerTick() {
        queueLock.lock()
        let alive = streamAlive
        let cachedBuf = lastPixelBuffer
        let elapsed = CFAbsoluteTimeGetCurrent() - lastLiveSampleTime
        let needIdr = forceNextIdr
        queueLock.unlock()

        guard alive, let pixBuf = cachedBuf else { return }
        let minIdle = max(0.004, (1.0 / Double(max(15, curFps))) * 1.15)
        if needIdr || elapsed >= minIdle {
            encodeImageBuffer(pixBuf)
        }
    }

    private func encodeImageBuffer(_ imageBuffer: CVImageBuffer) {
        queueLock.lock()
        guard streamAlive, let vt = vtSession else {
            queueLock.unlock()
            return
        }
        let forceKey = forceNextIdr
        forceNextIdr = false
        framePtsCounter &+= 1
        let ptsVal = framePtsCounter
        let fpsVal = max(15, curFps)
        queueLock.unlock()

        let pts = CMTime(value: ptsVal, timescale: CMTimeScale(fpsVal))
        let dur = CMTime(value: 1, timescale: CMTimeScale(fpsVal))
        var frameProps: CFDictionary? = nil
        if forceKey {
            frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary
        }

        var infoFlags = VTEncodeInfoFlags()
        _ = VTCompressionSessionEncodeFrame(
            vt,
            imageBuffer: imageBuffer,
            presentationTimeStamp: pts,
            duration: dur,
            frameProperties: frameProps,
            sourceFrameRefcon: nil,
            infoFlagsOut: &infoFlags
        )
    }

    fileprivate func handleEncodedSample(_ status: OSStatus, _ sampleBuffer: CMSampleBuffer?) {
        guard status == noErr, let sbuf = sampleBuffer, CMSampleBufferIsValid(sbuf) else { return }

        var isKeyframe = true
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sbuf, createIfNecessary: false)
            as? [[CFString: Any]],
            let first = attachments.first,
            let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool
        {
            isKeyframe = !notSync
        }

        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        var annexB = Data(capacity: isKeyframe ? 65536 : 16384)

        if isKeyframe, let fmt = CMSampleBufferGetFormatDescription(sbuf) {
            var paramCount: Int = 0
            var nalHeaderLen: Int32 = 0
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fmt,
                parameterSetIndex: 0,
                parameterSetPointerOut: nil,
                parameterSetSizeOut: nil,
                parameterSetCountOut: &paramCount,
                nalUnitHeaderLengthOut: &nalHeaderLen
            ) == noErr {
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt,
                        parameterSetIndex: idx,
                        parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size,
                        parameterSetCountOut: nil,
                        nalUnitHeaderLengthOut: nil
                    ) == noErr, let p = ptr, size > 0 {
                        annexB.append(contentsOf: startCode)
                        annexB.append(p, count: size)
                    }
                }
            }
        }

        guard let blockBuf = CMSampleBufferGetDataBuffer(sbuf) else { return }
        let totalLen = CMBlockBufferGetDataLength(blockBuf)
        guard totalLen > 4 else { return }

        var rawAvcc = Data(count: totalLen)
        let copyStatus = rawAvcc.withUnsafeMutableBytes { dst -> OSStatus in
            guard let base = dst.baseAddress else { return -1 }
            return CMBlockBufferCopyDataBytes(
                blockBuf,
                atOffset: 0,
                dataLength: totalLen,
                destination: base
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return }

        rawAvcc.withUnsafeBytes { rawPtr in
            guard let bytes = rawPtr.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            var offset = 0
            while offset + 4 <= totalLen {
                let naluLen =
                    (Int(bytes[offset]) << 24)
                    | (Int(bytes[offset + 1]) << 16)
                    | (Int(bytes[offset + 2]) << 8)
                    | Int(bytes[offset + 3])
                offset += 4
                if naluLen <= 0 || offset + naluLen > totalLen {
                    break
                }
                let nalType = bytes[offset] & 0x1F
                // Skip redundant SEI/filler if needed, keep all VCL & parameter NALUs
                if nalType != 12 {
                    annexB.append(contentsOf: startCode)
                    annexB.append(bytes.advanced(by: offset), count: naluLen)
                }
                offset += naluLen
            }
        }

        guard !annexB.isEmpty else { return }

        queueLock.lock()
        guard streamAlive else {
            queueLock.unlock()
            return
        }
        // Keep queue ultra-short (max 5 frames) so network hiccups never accumulate latency
        var shouldSignal = true
        if packetQueue.count >= 5 {
            packetQueue.removeFirst()
            forceNextIdr = true
            shouldSignal = false
        }
        packetQueue.append(annexB)
        queueLock.unlock()

        if shouldSignal {
            packetSem.signal()
        }
    }

    func popPacket(dstBuf: UnsafeMutablePointer<UInt8>, dstCap: Int32, timeoutMs: Int32) -> Int32 {
        queueLock.lock()
        if !streamAlive {
            queueLock.unlock()
            return -1
        }
        if !packetQueue.isEmpty {
            let pkt = packetQueue.removeFirst()
            queueLock.unlock()
            return copyPacket(pkt, to: dstBuf, cap: dstCap)
        }
        queueLock.unlock()

        let waitRes = packetSem.wait(timeout: .now() + .milliseconds(Int(max(1, timeoutMs))))
        if waitRes != .success {
            return 0
        }

        queueLock.lock()
        if !streamAlive {
            queueLock.unlock()
            return -1
        }
        guard !packetQueue.isEmpty else {
            queueLock.unlock()
            return 0
        }
        let pkt = packetQueue.removeFirst()
        queueLock.unlock()
        return copyPacket(pkt, to: dstBuf, cap: dstCap)
    }

    private func copyPacket(_ pkt: Data, to dstBuf: UnsafeMutablePointer<UInt8>, cap: Int32) -> Int32 {
        if pkt.count > Int(cap) {
            requestIdr()
            return 0
        }
        pkt.withUnsafeBytes { src in
            if let base = src.baseAddress {
                memcpy(dstBuf, base, pkt.count)
            }
        }
        return Int32(pkt.count)
    }

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard type == .screen, CMSampleBufferIsValid(sampleBuffer) else { return }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        queueLock.lock()
        lastPixelBuffer = pixelBuffer
        lastLiveSampleTime = CFAbsoluteTimeGetCurrent()
        queueLock.unlock()

        encodeImageBuffer(pixelBuffer)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        queueLock.lock()
        streamAlive = false
        queueLock.unlock()
        packetSem.signal()
    }
}

private let vtH264OutputCallback: VTCompressionOutputCallback = {
    outputCallbackRefCon,
    _,
    status,
    _,
    sampleBuffer in
    guard let refcon = outputCallbackRefCon else { return }
    let streamer = Unmanaged<LanBridgeMacH264Streamer>.fromOpaque(refcon).takeUnretainedValue()
    streamer.handleEncodedSample(status, sampleBuffer)
}

// ============================================================================
// 2. Fallback BGRA Frame Grabber (for TCP/WebSocket fallback when UDP blocked)
// ============================================================================

private final class LanBridgeSCKManager: NSObject, SCStreamOutput, SCStreamDelegate {
    static let shared = LanBridgeSCKManager()

    private let stateLock = NSLock()
    private let frameLock = NSLock()
    private let captureQueue = DispatchQueue(
        label: "com.lanbridge.sck.capture",
        qos: .userInteractive
    )

    private var activeStream: SCStream?
    private var curDisplayId: UInt32 = 0
    private var curReqW: Int32 = 0
    private var curReqH: Int32 = 0
    private var streamAlive: Bool = false

    private var frameBuffer = Data()
    private var frameW: Int32 = 0
    private var frameH: Int32 = 0
    private var frameSeq: UInt64 = 0

    func start(displayId: UInt32, width: Int32, height: Int32, fps: Int32) -> Int32 {
        let targetW = max(64, width & ~1)
        let targetH = max(64, height & ~1)
        _ = fps

        stateLock.lock()
        defer { stateLock.unlock() }

        // Keep running at max requested resolution & 60 Hz so multi-tab sessions never thrash SCStream!
        if activeStream != nil
            && streamAlive
            && curDisplayId == displayId
            && curReqW >= targetW
            && curReqH >= targetH
        {
            return 1
        }

        stopLocked()

        var shareableContent: SCShareableContent?
        let contentSem = DispatchSemaphore(value: 0)
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, _ in
            shareableContent = content
            contentSem.signal()
        }
        if contentSem.wait(timeout: .now() + 3.0) != .success {
            return 0
        }
        guard let content = shareableContent, !content.displays.isEmpty else {
            return 0
        }

        let chosenDisplay =
            content.displays.first(where: { displayId != 0 && $0.displayID == displayId })
            ?? content.displays.first!

        let filter = SCContentFilter(display: chosenDisplay, excludingWindows: [])
        let cfg = SCStreamConfiguration()
        cfg.width = Int(targetW)
        cfg.height = Int(targetH)
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: 60)
        cfg.pixelFormat = kCVPixelFormatType_32BGRA
        cfg.showsCursor = true
        cfg.queueDepth = 4

        let stream = SCStream(filter: filter, configuration: cfg, delegate: self)
        do {
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        } catch {
            return 0
        }

        var startOk = false
        let startSem = DispatchSemaphore(value: 0)
        stream.startCapture { err in
            startOk = (err == nil)
            startSem.signal()
        }
        if startSem.wait(timeout: .now() + 3.5) != .success || !startOk {
            return 0
        }

        frameLock.lock()
        streamAlive = true
        frameSeq = 0
        frameLock.unlock()

        activeStream = stream
        curDisplayId = displayId
        curReqW = targetW
        curReqH = targetH
        return 1
    }

    func stop() {
        stateLock.lock()
        stopLocked()
        stateLock.unlock()
    }

    private func stopLocked() {
        frameLock.lock()
        streamAlive = false
        frameLock.unlock()

        if let s = activeStream {
            activeStream = nil
            let stopSem = DispatchSemaphore(value: 0)
            s.stopCapture { _ in
                stopSem.signal()
            }
            _ = stopSem.wait(timeout: .now() + 1.0)
        }

        frameLock.lock()
        frameBuffer = Data()
        frameW = 0
        frameH = 0
        frameSeq = 0
        frameLock.unlock()
    }

    func grabBGRA(
        dstBuf: UnsafeMutablePointer<UInt8>,
        dstCap: Int32,
        lastSeq: UInt64,
        outW: UnsafeMutablePointer<Int32>,
        outH: UnsafeMutablePointer<Int32>,
        outSeq: UnsafeMutablePointer<UInt64>
    ) -> Int32 {
        frameLock.lock()
        defer { frameLock.unlock() }

        if !streamAlive {
            return -1
        }
        if frameSeq == 0 || frameSeq == lastSeq {
            outSeq.pointee = frameSeq
            return 0
        }

        let needed = Int(frameW) * Int(frameH) * 4
        outW.pointee = frameW
        outH.pointee = frameH
        outSeq.pointee = frameSeq

        if needed <= 0 || frameBuffer.count < needed {
            return 0
        }
        if Int(dstCap) < needed {
            return -2
        }

        frameBuffer.withUnsafeBytes { rawSrc in
            if let srcPtr = rawSrc.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                memcpy(dstBuf, srcPtr, needed)
            }
        }
        return 1
    }

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard type == .screen, CMSampleBufferIsValid(sampleBuffer) else { return }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }

        let w = CVPixelBufferGetWidth(pixelBuffer)
        let h = CVPixelBufferGetHeight(pixelBuffer)
        let bpr = CVPixelBufferGetBytesPerRow(pixelBuffer)
        guard w > 0, h > 0, let base = CVPixelBufferGetBaseAddress(pixelBuffer) else { return }

        let rowBytes = w * 4
        let totalBytes = rowBytes * h
        let srcPtr = base.assumingMemoryBound(to: UInt8.self)

        frameLock.lock()
        if frameBuffer.count != totalBytes {
            frameBuffer = Data(count: totalBytes)
        }
        frameBuffer.withUnsafeMutableBytes { rawDst in
            guard let dstPtr = rawDst.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            if bpr == rowBytes {
                memcpy(dstPtr, srcPtr, totalBytes)
            } else {
                for row in 0..<h {
                    memcpy(
                        dstPtr.advanced(by: row * rowBytes),
                        srcPtr.advanced(by: row * bpr),
                        rowBytes
                    )
                }
            }
        }
        frameW = Int32(w)
        frameH = Int32(h)
        frameSeq &+= 1
        frameLock.unlock()
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        frameLock.lock()
        streamAlive = false
        frameLock.unlock()
    }
}

// ============================================================================
// 3. Exported C-ABI Entrypoints
// ============================================================================

@_cdecl("lb_sck_available")
public func lb_sck_available() -> Int32 {
    return 1
}

@_cdecl("lb_h264_start")
public func lb_h264_start(
    _ displayId: UInt32,
    _ width: Int32,
    _ height: Int32,
    _ fps: Int32,
    _ bitrate: Int32
) -> Int32 {
    return LanBridgeMacH264Streamer.shared.start(
        displayId: displayId,
        width: width,
        height: height,
        fps: fps,
        bitrate: bitrate
    )
}

@_cdecl("lb_h264_request_idr")
public func lb_h264_request_idr() {
    LanBridgeMacH264Streamer.shared.requestIdr()
}

@_cdecl("lb_h264_pop_packet")
public func lb_h264_pop_packet(
    _ dstBuf: UnsafeMutablePointer<UInt8>,
    _ dstCap: Int32,
    _ timeoutMs: Int32
) -> Int32 {
    return LanBridgeMacH264Streamer.shared.popPacket(
        dstBuf: dstBuf,
        dstCap: dstCap,
        timeoutMs: timeoutMs
    )
}

@_cdecl("lb_h264_stop")
public func lb_h264_stop() {
    LanBridgeMacH264Streamer.shared.stop()
}

@_cdecl("lb_sck_start")
public func lb_sck_start(
    _ displayId: UInt32,
    _ width: Int32,
    _ height: Int32,
    _ fps: Int32
) -> Int32 {
    return LanBridgeSCKManager.shared.start(
        displayId: displayId,
        width: width,
        height: height,
        fps: fps
    )
}

@_cdecl("lb_sck_grab_bgra")
public func lb_sck_grab_bgra(
    _ dstBuf: UnsafeMutablePointer<UInt8>,
    _ dstCap: Int32,
    _ lastSeq: UInt64,
    _ outW: UnsafeMutablePointer<Int32>,
    _ outH: UnsafeMutablePointer<Int32>,
    _ outSeq: UnsafeMutablePointer<UInt64>
) -> Int32 {
    return LanBridgeSCKManager.shared.grabBGRA(
        dstBuf: dstBuf,
        dstCap: dstCap,
        lastSeq: lastSeq,
        outW: outW,
        outH: outH,
        outSeq: outSeq
    )
}

@_cdecl("lb_sck_stop")
public func lb_sck_stop() {
    LanBridgeSCKManager.shared.stop()
}

@_cdecl("lb_mac_request_accessibility")
public func lb_mac_request_accessibility() -> Int32 {
    let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
    let opts = [key: true] as CFDictionary
    return AXIsProcessTrustedWithOptions(opts) ? 1 : 0
}

// ============================================================================
// 3. Global Hotkey (Carbon RegisterEventHotKey: Control+1, zero TCC & zero re-entrancy)
// ============================================================================

private let kLanBridgeHotKeySignature: OSType = 0x4C42_534E // 'LBSN'
private let kLanBridgeHotKeyID: UInt32 = 1

private final class LanBridgeMacHotKeyManager {
    static let shared = LanBridgeMacHotKeyManager()

    private let lock = NSLock()
    private var hotKeyRef: EventHotKeyRef?
    private var handlerRef: EventHandlerRef?
    private var pendingTriggers: Int32 = 0

    func register() -> Int32 {
        var result: OSStatus = noErr
        let work = {
            self.unregisterOnMain()

            var eventType = EventTypeSpec(
                eventClass: OSType(kEventClassKeyboard),
                eventKind: UInt32(kEventHotKeyPressed)
            )
            var newHandler: EventHandlerRef?
            let installStatus = InstallEventHandler(
                GetApplicationEventTarget(),
                macHotKeyEventHandler,
                1,
                &eventType,
                Unmanaged.passUnretained(self).toOpaque(),
                &newHandler
            )
            if installStatus != noErr {
                result = installStatus
                return
            }

            let hotKeyID = EventHotKeyID(
                signature: kLanBridgeHotKeySignature,
                id: kLanBridgeHotKeyID
            )
            var newHotKey: EventHotKeyRef?
            let regStatus = RegisterEventHotKey(
                UInt32(kVK_ANSI_1),
                UInt32(controlKey),
                hotKeyID,
                GetApplicationEventTarget(),
                0,
                &newHotKey
            )
            if regStatus != noErr {
                if let h = newHandler {
                    RemoveEventHandler(h)
                }
                result = regStatus
                return
            }

            self.handlerRef = newHandler
            self.hotKeyRef = newHotKey
            result = noErr
        }

        if Thread.isMainThread {
            work()
        } else {
            DispatchQueue.main.sync(execute: work)
        }
        return Int32(result)
    }

    func unregister() {
        let work = {
            self.unregisterOnMain()
        }
        if Thread.isMainThread {
            work()
        } else {
            DispatchQueue.main.sync(execute: work)
        }
    }

    private func unregisterOnMain() {
        if let hk = hotKeyRef {
            UnregisterEventHotKey(hk)
            hotKeyRef = nil
        }
        if let h = handlerRef {
            RemoveEventHandler(h)
            handlerRef = nil
        }
        lock.lock()
        pendingTriggers = 0
        lock.unlock()
    }

    fileprivate func recordTrigger() {
        lock.lock()
        if pendingTriggers < 16 {
            pendingTriggers += 1
        }
        lock.unlock()
    }

    func consumeTriggers() -> Int32 {
        lock.lock()
        let count = pendingTriggers
        pendingTriggers = 0
        lock.unlock()
        return count
    }
}

private func macHotKeyEventHandler(
    _ nextHandler: EventHandlerCallRef?,
    _ theEvent: EventRef?,
    _ userData: UnsafeMutableRawPointer?
) -> OSStatus {
    guard let event = theEvent, let ptr = userData else {
        return OSStatus(eventNotHandledErr)
    }
    var hotKeyID = EventHotKeyID()
    let status = GetEventParameter(
        event,
        EventParamName(kEventParamDirectObject),
        EventParamType(typeEventHotKeyID),
        nil,
        MemoryLayout<EventHotKeyID>.size,
        nil,
        &hotKeyID
    )
    if status == noErr
        && hotKeyID.signature == kLanBridgeHotKeySignature
        && hotKeyID.id == kLanBridgeHotKeyID
    {
        // Only bump a native counter — never re-enter Python/Tcl from Carbon event dispatch.
        let mgr = Unmanaged<LanBridgeMacHotKeyManager>.fromOpaque(ptr).takeUnretainedValue()
        mgr.recordTrigger()
        return noErr
    }
    return OSStatus(eventNotHandledErr)
}

@_cdecl("lb_mac_hotkey_register_poll")
public func lb_mac_hotkey_register_poll() -> Int32 {
    return LanBridgeMacHotKeyManager.shared.register()
}

@_cdecl("lb_mac_hotkey_consume")
public func lb_mac_hotkey_consume() -> Int32 {
    return LanBridgeMacHotKeyManager.shared.consumeTriggers()
}

@_cdecl("lb_mac_hotkey_unregister")
public func lb_mac_hotkey_unregister() {
    LanBridgeMacHotKeyManager.shared.unregister()
}
