import ApplicationServices
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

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
    private var curFps: Int32 = 0
    private var streamAlive: Bool = false

    private var frameBuffer = Data()
    private var frameW: Int32 = 0
    private var frameH: Int32 = 0
    private var frameSeq: UInt64 = 0

    func start(displayId: UInt32, width: Int32, height: Int32, fps: Int32) -> Int32 {
        let targetW = max(64, width & ~1)
        let targetH = max(64, height & ~1)
        let targetFps = max(5, min(60, fps))

        stateLock.lock()
        defer { stateLock.unlock() }

        if activeStream != nil
            && streamAlive
            && curDisplayId == displayId
            && curReqW == targetW
            && curReqH == targetH
            && curFps == targetFps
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
            content.displays.first(where: { $0.displayID == displayId })
            ?? content.displays.first!

        let filter = SCContentFilter(display: chosenDisplay, excludingWindows: [])
        let cfg = SCStreamConfiguration()
        cfg.width = Int(targetW)
        cfg.height = Int(targetH)
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(targetFps))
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
        curFps = targetFps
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

@_cdecl("lb_sck_available")
public func lb_sck_available() -> Int32 {
    return 1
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
