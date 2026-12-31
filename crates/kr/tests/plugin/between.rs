// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stands between the main process and the holder of a session.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn socket(home: &Path, session: &str) -> PathBuf {
    home.join(".kalareach/run/s").join(session)
}

/// Shows all that passes, in either direction, to `sees`, which may change it. False: the
/// connection breaks there. It counts for whoever connects from now on.
pub fn stand(home: &Path, session: &str, sees: impl Fn(&mut [u8]) -> bool + Send + Sync + 'static) {
    let (socket, holder, ours) = (socket(home, session), home.join("holder"), home.join("ours"));
    // Ours takes the holder's place in one step. A holder that nobody is connected to ends its
    // session when it finds no file there, as after `kr uninstall`.
    std::fs::hard_link(&socket, &holder).unwrap();
    let listener = UnixListener::bind(&ours).unwrap();
    std::fs::rename(&ours, &socket).unwrap();
    let sees = Arc::new(sees);
    let passes = move |mut from: UnixStream, mut to: UnixStream| {
        let mut bytes = vec![0; 1 << 16];
        while let Ok(len @ 1..) = from.read(&mut bytes) {
            let bytes = &mut bytes[..len];
            if !sees(bytes) || to.write_all(bytes).is_err() {
                break;
            }
        }
        let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
    };
    std::thread::spawn(move || {
        for main in listener.incoming().flatten() {
            let Ok(there) = UnixStream::connect(&holder) else { return };
            let (back, forth) = (there.try_clone().unwrap(), main.try_clone().unwrap());
            let (passes, answers) = (passes.clone(), passes.clone());
            std::thread::spawn(move || passes(main, there));
            std::thread::spawn(move || answers(back, forth));
        }
    });
}
