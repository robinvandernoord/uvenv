use crate::cli::{OutputFormat, Process, ThawOptions};
use crate::lockfile::types::AutoDeserialize;
use crate::lockfile::v0::LockfileV0;
use crate::lockfile::v1::LockfileV1;
use anyhow::{Context, bail};
use core::fmt::Debug;
use owo_colors::OwoColorize;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
struct OnlyVersion {
    // only load version first. Other fields may change but this will remain the same.
    version: i8,
}

pub trait Thaw: Sized + Debug + DeserializeOwned {
    async fn thaw(
        options: &ThawOptions,
        data: &[u8],
        format: OutputFormat,
    ) -> anyhow::Result<i32>;
}

/// Read the first default lockfile that exists: uvenv.lock, uvenv.toml, then uvenv.json.
async fn search_default_files() -> anyhow::Result<(&'static str, Vec<u8>)> {
    let possible_files = ["uvenv.lock", "uvenv.toml", "uvenv.json"];

    for filename in possible_files {
        match tokio::fs::read(filename).await {
            Ok(contents) => return Ok((filename, contents)),
            Err(err) if err.kind() == ErrorKind::NotFound => {},
            // the file exists but can't be read: report that instead of moving on.
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Could not read lockfile '{}'", filename.red()));
            },
        }
    }

    bail!("Could not find a lockfile (looked for uvenv.lock, uvenv.toml and uvenv.json)")
}

impl Process for ThawOptions {
    async fn process(self) -> anyhow::Result<i32> {
        let (shown_filename, contents) = if self.filename.is_empty() {
            // try to find file instead:
            search_default_files().await?
        } else {
            let file_contents = tokio::fs::read(&self.filename)
                .await
                .with_context(|| format!("Could not read lockfile '{}'", self.filename.red()))?;
            (self.filename.as_str(), file_contents)
        };

        if let Some((version, format)) = OnlyVersion::auto(&contents) {
            match version {
                OnlyVersion { version: 0 } => LockfileV0::thaw(&self, &contents, format).await,
                OnlyVersion { version: 1 } => LockfileV1::thaw(&self, &contents, format).await,
                OnlyVersion {
                    version: unsupported,
                } => {
                    bail!(
                        "Unsupported lockfile version {unsupported} in '{}'; supported versions are 0 and 1",
                        shown_filename.red()
                    )
                },
            }
        } else {
            bail!(
                "Could not parse '{}' as a lockfile (expected TOML, JSON or msgpack with a 'version' field)",
                shown_filename.red()
            );
        }
    }
}
