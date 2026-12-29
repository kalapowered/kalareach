// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Downloads the manifest of a channel and the program it names.

use super::manifest::{self, File, Manifest};
use anyhow::{Context, bail, ensure};
use data_encoding::HEXLOWER;
use ring::digest;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// A download that takes longer than this is stuck.
const LONGEST: Duration = Duration::from_secs(15 * 60);
/// The list of versions is small, so one that trickles in is stuck too.
const LIST: Duration = Duration::from_secs(60);
const MANIFEST_SIZE: usize = 64 << 10;

/// Where the downloads are. Tests serve their own. Whatever is there, only our signature counts.
pub fn downloads() -> String {
    std::env::var("KR_DOWNLOADS").unwrap_or_else(|_| kr_brand::DOWNLOADS.to_owned())
}

/// The newest version of a channel, or nothing if the channel has none yet.
pub async fn manifest(client: &reqwest::Client, channel: &str) -> anyhow::Result<Option<Manifest>> {
    tokio::time::timeout(LIST, list(client, channel))
        .await
        .context("The download server takes too long to answer.")?
}

async fn list(client: &reqwest::Client, channel: &str) -> anyhow::Result<Option<Manifest>> {
    let url = format!("{}/{channel}.manifest", downloads());
    let Some(bytes) = small(client, &url, MANIFEST_SIZE).await? else { return Ok(None) };
    let manifest = manifest::open(&bytes, &kr_brand::RELEASE_KEYS)
        .context("The list of versions can't be trusted")?;
    ensure!(manifest.channel == channel, "The list of versions is for another channel.");
    Ok(Some(manifest))
}

/// A small file of the download server, or nothing if it isn't there.
pub async fn small(
    client: &reqwest::Client,
    url: &str,
    most: usize,
) -> anyhow::Result<Option<Vec<u8>>> {
    let mut response =
        client.get(url).send().await.context("Couldn't reach the download server.")?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(response.status().is_success(), "The download server answered {}.", response.status());
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("The connection broke off.")? {
        ensure!(bytes.len() + chunk.len() <= most, "A list from the download server is too big.");
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// Downloads a program into `folder` as `kr`, checked against the manifest.
pub async fn program(client: &reqwest::Client, file: &File, folder: &Path) -> anyhow::Result<()> {
    let url = format!("{}/{}", downloads(), file.path);
    let packed = folder.join("kr.gz");
    let download = async {
        let response =
            client.get(url).send().await.context("Couldn't reach the download server.")?;
        ensure!(
            response.status().is_success(),
            "The download server answered {}.",
            response.status()
        );
        save(response, file, &packed).await
    };
    tokio::time::timeout(LONGEST, download).await.context("The download took too long.")??;
    unpack(&packed, &folder.join(super::versions::PROGRAM), file.unpacked)?;
    std::fs::remove_file(packed)?;
    Ok(())
}

async fn save(mut response: reqwest::Response, file: &File, into: &Path) -> anyhow::Result<()> {
    let mut out = std::fs::File::create(into).map_err(disk)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut size = 0;
    while let Some(chunk) = response.chunk().await.context("The connection broke off.")? {
        size += chunk.len() as u64;
        ensure!(size <= file.size, "The download is bigger than it should be.");
        hash.update(&chunk);
        out.write_all(&chunk).map_err(disk)?;
    }
    ensure!(size == file.size, "The download broke off.");
    if HEXLOWER.encode(hash.finish().as_ref()) != file.sha256 {
        bail!("The download doesn't match what was published.");
    }
    Ok(())
}

fn unpack(packed: &Path, into: &Path, size: u64) -> anyhow::Result<()> {
    let mut from = flate2::read::GzDecoder::new(std::fs::File::open(packed)?).take(size + 1);
    let mut out = std::fs::File::create(into).map_err(disk)?;
    let written = std::io::copy(&mut from, &mut out).map_err(disk)?;
    ensure!(written == size, "The download unpacks to the wrong size.");
    super::versions::make_runnable(into)?;
    out.sync_all().map_err(disk)?;
    Ok(())
}

/// Says what to do about the one disk error that a person can fix.
pub fn disk(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::StorageFull {
        anyhow::Error::new(error).context("The disk is full. Free some space and try again.")
    } else {
        anyhow::Error::new(error).context("Couldn't write to the disk.")
    }
}
