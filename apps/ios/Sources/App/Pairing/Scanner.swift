// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The camera that reads the QR code on the computer's screen.

@preconcurrency import AVFoundation
import SwiftUI

struct Scanner: UIViewRepresentable {
    /// Called with each QR code seen, on the main thread.
    let found: (String) -> Void

    func makeUIView(context: Context) -> ScannerView {
        let view = ScannerView()
        view.found = found
        view.start()
        return view
    }

    func updateUIView(_ view: ScannerView, context: Context) { view.found = found }

    static func dismantleUIView(_ view: ScannerView, coordinator: ()) { view.stop() }

    static var hasCamera: Bool { AVCaptureDevice.default(for: .video) != nil }
}

final class ScannerView: UIView, AVCaptureMetadataOutputObjectsDelegate {
    var found: (String) -> Void = { _ in }
    private let session = AVCaptureSession()
    /// Starting and stopping the camera blocks, so it happens off the main thread.
    private let queue = DispatchQueue(label: "to.kala.reach.camera")
    private var configured = false

    override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
    private var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }

    func start() {
        preview.session = session
        preview.videoGravity = .resizeAspectFill
        configure()
    }

    private func configure() {
        guard !configured, let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device), session.canAddInput(input)
        else { return }
        configured = true
        session.addInput(input)
        let output = AVCaptureMetadataOutput()
        guard session.canAddOutput(output) else { return }
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        output.metadataObjectTypes = [.qr]
        let session = session
        queue.async { session.startRunning() }
    }

    func stop() {
        let session = session
        queue.async { session.stopRunning() }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard let connection = preview.connection,
              let orientation = window?.windowScene?.effectiveGeometry.interfaceOrientation else { return }
        let angle: CGFloat = switch orientation {
        case .landscapeLeft: 180
        case .landscapeRight: 0
        case .portraitUpsideDown: 270
        default: 90
        }
        if connection.isVideoRotationAngleSupported(angle) { connection.videoRotationAngle = angle }
    }

    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection
    ) {
        guard let text = (objects.first as? AVMetadataMachineReadableCodeObject)?.stringValue else { return }
        MainActor.assumeIsolated { found(text) }
    }
}
