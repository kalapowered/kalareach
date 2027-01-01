// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import UniformTypeIdentifiers
import XCTest

extension Screens {
    /// A Live Photo is sent as the picture in it, which then loses its place as any photo does. Without a
    /// picture there is no kind, and what comes has to be one that can be read.
    func testALivePhotoIsSentAsAPicture() throws {
        let live = try XCTUnwrap(UTType("com.apple.live-photo-bundle"))
        XCTAssertEqual(stillPicture(in: [live, .heic, .jpeg]), .heic)
        XCTAssertEqual(stillPicture(in: [.livePhoto, .jpeg]), .jpeg)
        XCTAssertEqual(stillPicture(in: [.png]), .png)
        XCTAssertNil(stillPicture(in: [live]))
        // Of these only a screenshot and a GIF stay as they are.
        XCTAssertEqual([UTType.png, .gif, .heic, .heics, .rawImage, UTType("public.avif"), nil].filter(goesAsItIs), [.png, .gif])
    }
}
