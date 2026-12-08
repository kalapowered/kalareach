// Reads a picture of the simulator's screen with the system's text recognition (the Vision
// framework) and looks for labels in what it read.
//
//   xcrun swift scripts/lib/ios-read-labels.swift <picture.png> <label>...
//
// It prints the text it read, and the labels it did not find. A label is found where one recognised
// line equals it (case aside), so that the word inside a sentence of the page does not count.
// Exit status: 0 when every label was found, 1 when one was not, 2 for a usage fault or a picture
// that could not be read.
import AppKit
import Vision

guard CommandLine.arguments.count >= 3,
    let image = NSImage(contentsOfFile: CommandLine.arguments[1]),
    let picture = image.cgImage(forProposedRect: nil, context: nil, hints: nil)
else {
    FileHandle.standardError.write(Data("read-labels: no image to read, or no label to look for\n".utf8))
    exit(2)
}
let labels = Array(CommandLine.arguments.dropFirst(2))
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
do {
    try VNImageRequestHandler(cgImage: picture, options: [:]).perform([request])
} catch {
    FileHandle.standardError.write(Data("read-labels: the text could not be recognised: \(error)\n".utf8))
    exit(2)
}
let read = (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
print("text read from the screen: \(read.joined(separator: " | "))")
let missing = labels.filter { label in
    !read.contains { $0.trimmingCharacters(in: .whitespaces).caseInsensitiveCompare(label) == .orderedSame }
}
if !missing.isEmpty {
    print("labels not found: \(missing.joined(separator: ", "))")
    exit(1)
}
