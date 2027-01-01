// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a screen shows at this moment, for the session's task while it types and follows no output.

use crate::hold::News;
use crate::term::View;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

pub struct Now<'a> {
    pub view: &'a mut View,
    /// The end of what the view has had, where a character or a sequence is only half there.
    pub half: &'a [u8],
    pub news: &'a mut Receiver<News>,
    /// What was taken from `news` here, which the task still has to follow.
    pub unread: &'a mut VecDeque<News>,
}

impl Now<'_> {
    /// Lets this time pass. What is printed meanwhile is taken, so that nothing waits behind it.
    pub async fn wait(&mut self, time: Duration) {
        let take = async {
            while let Some(news) = self.news.recv().await {
                self.unread.push_back(news);
            }
        };
        let _ = timeout(time, take).await;
    }

    /// The rows as plain text.
    pub fn rows(&mut self) -> Vec<String> {
        while let Ok(news) = self.news.try_recv() {
            self.unread.push_back(news);
        }
        if self.unread.is_empty() {
            return self.view.text_rows();
        }
        let drawn = self.view.snapshot_within(0);
        let mut ahead = View::restore(self.view.dimensions(), self.view.offset(), &drawn, "");
        ahead.output(self.half);
        for news in &*self.unread {
            match news {
                News::Output { offset, bytes } => {
                    ahead.skip_to(*offset);
                    ahead.output(bytes);
                }
                News::Size(size) => ahead.size(*size),
                News::Typed(_) | News::Desk(_) | News::Ended { .. } => {}
            }
        }
        ahead.text_rows()
    }
}

/// Keeps the end of the output that the view asks for again, from `pending` on. `offset`: where
/// these bytes start, which the view has had now.
pub fn keep_half(half: &mut Vec<u8>, pending: u64, offset: u64, bytes: &[u8]) {
    // It can have begun in an earlier read.
    if let Some(from) = pending.checked_sub(offset) {
        *half = bytes.get(from as usize..).unwrap_or_default().to_vec();
    } else {
        half.extend_from_slice(bytes);
    }
}

/// The next of them for the session's task.
pub async fn next(unread: &mut VecDeque<News>, news: &mut Receiver<News>) -> Option<News> {
    match unread.pop_front() {
        Some(first) => Some(first),
        None => news.recv().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::TermSize;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn what_waits_is_seen_and_still_comes() {
        let all = "one\r\n\x1b[1m› Yes\x1b[0m".as_bytes();
        // In the middle of a character, of a sequence, and between two of them. One byte is read at
        // a time, so that the sign comes in three reads.
        for cut in [0, 2, 7, 10, 11, all.len()] {
            let mut view = View::new(TermSize { cols: 20, rows: 4 }, 0, "s");
            let mut half = Vec::new();
            for at in 0..cut {
                view.output(&all[at..=at]);
                keep_half(&mut half, view.offset(), at as u64, &all[at..=at]);
            }
            let (send, mut news) = mpsc::channel(4);
            let bytes = all[cut..].to_vec();
            send.send(News::Output { offset: cut as u64, bytes }).await.unwrap();
            let mut unread = VecDeque::new();
            let mut now =
                Now { view: &mut view, half: &half, news: &mut news, unread: &mut unread };
            assert_eq!(now.rows(), ["one", "› Yes", "", ""], "{cut}");
            now.wait(Duration::from_millis(1)).await;
            assert_eq!(now.rows(), ["one", "› Yes", "", ""], "{cut}");
            let first = next(&mut unread, &mut news).await;
            assert!(matches!(first, Some(News::Output { offset, .. }) if offset == cut as u64));
            assert!(unread.is_empty());
        }
    }
}
