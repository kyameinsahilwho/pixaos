// pixacast-audio: native macOS 13+ ScreenCaptureKit system audio capturer.
// Streams raw interleaved 48 kHz 2-channel signed 16-bit little-endian PCM (pcm_s16le)
// to stdout — zero third-party virtual audio drivers (no BlackHole) required.

import AppKit
import AVFoundation
import CoreGraphics
import CoreMedia
import Foundation
import ScreenCaptureKit

@available(macOS 13.0, *)
final class AudioOutput: NSObject, SCStreamOutput, SCStreamDelegate {
    private let stdout = FileHandle.standardOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .audio, sampleBuffer.isValid else { return }
        guard let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc) else {
            return
        }
        let asbd = asbdPtr.pointee
        guard asbd.mFormatID == kAudioFormatLinearPCM, asbd.mSampleRate == 48_000,
              asbd.mBitsPerChannel == 32, asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0 else {
            fputs("pixacast-audio: unexpected system audio format\n", stderr)
            exit(1)
        }
        let numFrames = CMSampleBufferGetNumSamples(sampleBuffer)
        if numFrames <= 0 { return }

        var blockBuffer: CMBlockBuffer?
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        let channels = max(1, Int(asbd.mChannelsPerFrame))
        let listByteSize = MemoryLayout<AudioBufferList>.size + max(0, channels - 1) * MemoryLayout<AudioBuffer>.size
        let rawList = UnsafeMutableRawPointer.allocate(byteCount: listByteSize, alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { rawList.deallocate() }
        let ablPtr = rawList.bindMemory(to: AudioBufferList.self, capacity: 1)

        let status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: listByteSize,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &blockBuffer
        )
        guard status == noErr else { return }

        let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
        if buffers.isEmpty { return }

        var out = Data(count: numFrames * 4) // 2 channels * Int16 (2 bytes)
        out.withUnsafeMutableBytes { dstRaw in
            let dst = dstRaw.bindMemory(to: Int16.self)
            @inline(__always) func toS16(_ x: Float) -> Int16 {
                let c = x.isFinite ? max(-1.0, min(1.0, x)) : 0
                return Int16((c * 32767.0).rounded()).littleEndian
            }
            if isNonInterleaved {
                guard let lPtr = buffers[0].mData?.bindMemory(to: Float.self, capacity: numFrames) else { return }
                let rPtr = (buffers.count > 1 ? buffers[1].mData : buffers[0].mData)?.bindMemory(to: Float.self, capacity: numFrames)
                for i in 0..<numFrames {
                    dst[i * 2] = toS16(lPtr[i])
                    dst[i * 2 + 1] = toS16(rPtr?[i] ?? lPtr[i])
                }
            } else {
                guard let src = buffers[0].mData?.bindMemory(to: Float.self, capacity: numFrames * channels) else { return }
                if channels >= 2 {
                    for i in 0..<numFrames {
                        dst[i * 2] = toS16(src[i * channels])
                        dst[i * 2 + 1] = toS16(src[i * channels + 1])
                    }
                } else {
                    for i in 0..<numFrames {
                        let s = toS16(src[i])
                        dst[i * 2] = s
                        dst[i * 2 + 1] = s
                    }
                }
            }
        }
        do { try stdout.write(contentsOf: out) } catch { exit(0) }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        fputs("pixacast-audio: stream stopped: \(error.localizedDescription)\n", stderr)
        exit(1)
    }
}

@available(macOS 13.0, *)
private func windowLabel(_ window: SCWindow) -> String? {
    guard window.windowLayer == 0, let title = window.title, !title.isEmpty,
          let owner = window.owningApplication, owner.bundleIdentifier != "com.pixaos.pixacast" else { return nil }
    return "\(title.replacingOccurrences(of: "\n", with: " ")) — \(owner.applicationName)"
}

@available(macOS 13.0, *)
@MainActor
func runCapture() async {
    do {
        let args = Array(CommandLine.arguments.dropFirst())
        if args.first == "--windows" && !CGPreflightScreenCaptureAccess() { exit(0) }
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        if args.first == "--windows" {
            print(content.windows.compactMap(windowLabel).joined(separator: "\n"))
            exit(0)
        }
        guard let display = content.displays.first(where: { $0.displayID == CGMainDisplayID() })
            ?? content.displays.first else {
            fputs("pixacast-audio: no active display found\n", stderr)
            exit(1)
        }
        if args.count == 2 && args[0] == "--window-bounds" {
            let target = args[1]
            guard let window = content.windows.first(where: { windowLabel($0) == target })
                ?? content.windows.first(where: { windowLabel($0)?.localizedCaseInsensitiveContains(target) == true }) else {
                exit(2)
            }
            let crop = display.frame.intersection(window.frame)
            guard !crop.isNull, crop.width >= 64, crop.height >= 64 else { exit(2) }
            let scale = NSScreen.screens.first(where: {
                ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == display.displayID
            })?.backingScaleFactor ?? 1
            let x = Int(((crop.minX - display.frame.minX) * scale).rounded(.up))
            let y = Int(((crop.minY - display.frame.minY) * scale).rounded(.up))
            let width = Int(((crop.maxX - display.frame.minX) * scale).rounded(.down)) - x
            let height = Int(((crop.maxY - display.frame.minY) * scale).rounded(.down)) - y
            print("\(x),\(y),\(width),\(height)")
            exit(0)
        }
        let filter = SCContentFilter(display: display, excludingApplications: [], exceptingWindows: [])
        let config = SCStreamConfiguration()
        config.capturesAudio = true
        config.excludesCurrentProcessAudio = true
        config.sampleRate = 48_000
        config.channelCount = 2
        // Minimal dummy video so ScreenCaptureKit only spends CPU on audio.
        config.width = 2
        config.height = 2
        config.minimumFrameInterval = CMTime(value: 1, timescale: 1)

        let output = AudioOutput()
        let queue = DispatchQueue(label: "com.pixaos.pixacast.audio", qos: .userInteractive)
        let stream = SCStream(filter: filter, configuration: config, delegate: output)
        try stream.addStreamOutput(output, type: .audio, sampleHandlerQueue: queue)
        try await stream.startCapture()

        while getppid() != 1 {
            try await Task.sleep(nanoseconds: 1_000_000_000)
        }
        try await stream.stopCapture()
        withExtendedLifetime(output) {}
    } catch {
        fputs("pixacast-audio: \(error.localizedDescription)\n", stderr)
        exit(1)
    }
}

signal(SIGPIPE, SIG_IGN)
signal(SIGINT) { _ in exit(0) }
signal(SIGTERM) { _ in exit(0) }

if CommandLine.arguments.dropFirst().first == "--version" {
    print("pixacast-audio 1.0.1")
    exit(0)
}

if #available(macOS 13.0, *) {
    Task { await runCapture() }
    dispatchMain()
} else {
    fputs("pixacast-audio: requires macOS 13.0 or newer\n", stderr)
    exit(1)
}
