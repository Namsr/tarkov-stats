use super::{Asset, asset_response, hash};
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};

#[derive(Clone)]
pub(super) struct Module {
    hash: String,
    asset: Asset,
}

#[derive(Deserialize)]
struct Manifest {
    version: u8,
    hash: String,
    bytes: usize,
}

impl Module {
    pub(super) fn load(
        name: &str,
        label: &str,
        env: &str,
        default_root: &str,
    ) -> Result<Self, String> {
        let root = PathBuf::from(std::env::var(env).unwrap_or_else(|_| default_root.into()));
        let mut encoded = Vec::new();
        let missing = |_| format!("{label} browser module is unavailable");
        std::fs::File::open(root.join("manifest.json"))
            .map_err(missing)?
            .take(4097)
            .read_to_end(&mut encoded)
            .map_err(missing)?;
        if encoded.len() > 4096 {
            return Err(format!("{label} browser manifest exceeds its limit"));
        }
        let invalid = || format!("invalid {label} browser manifest");
        let manifest: Manifest = serde_json::from_slice(&encoded).map_err(|_| invalid())?;
        if manifest.version != 1
            || !hash(&manifest.hash)
            || !(1..=1048576).contains(&manifest.bytes)
        {
            return Err(invalid());
        }
        let mut body = Vec::new();
        std::fs::File::open(root.join(&manifest.hash).join(format!("{name}.js")))
            .map_err(missing)?
            .take(manifest.bytes as u64 + 1)
            .read_to_end(&mut body)
            .map_err(missing)?;
        if body.len() != manifest.bytes || format!("{:x}", Sha256::digest(&body)) != manifest.hash {
            return Err(format!("{label} browser asset checksum mismatch"));
        }
        let etag = HeaderValue::from_str(&format!("{:?}", manifest.hash)).map_err(|_| invalid())?;
        Ok(Self {
            hash: manifest.hash,
            asset: Asset {
                body: Bytes::from(body),
                kind: "text/javascript; charset=utf-8",
                etag,
            },
        })
    }

    pub(super) fn path(&self, name: &str) -> String {
        format!("/_rust/client/{name}/{}/{name}.js", self.hash)
    }

    pub(super) fn respond(&self, version: &str, headers: &HeaderMap) -> Response {
        if self.hash == version {
            asset_response(&self.asset, headers)
        } else {
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

#[derive(Clone)]
pub(super) struct StyledPage {
    hash: String,
    files: std::collections::HashMap<String, Asset>,
}

#[derive(Deserialize)]
struct StyledManifest {
    version: u8,
    hash: String,
    files: std::collections::HashMap<String, StyledMeta>,
}

#[derive(Deserialize)]
struct StyledMeta {
    bytes: usize,
    sha256: String,
}

impl StyledPage {
    pub(super) fn load(
        name: &str,
        label: &str,
        env: &str,
        default_root: &str,
        extra_images: &[&str],
    ) -> Result<Self, String> {
        let root = PathBuf::from(std::env::var(env).unwrap_or_else(|_| default_root.into()));
        let mut encoded = Vec::new();
        let missing = |_| format!("{label} browser bundle is unavailable");
        let bad = || format!("invalid {label} browser bundle manifest");
        std::fs::File::open(root.join("manifest.json"))
            .map_err(missing)?
            .take(4097)
            .read_to_end(&mut encoded)
            .map_err(missing)?;
        if encoded.len() > 4096 {
            return Err(bad());
        }
        let manifest: StyledManifest = serde_json::from_slice(&encoded).map_err(|_| bad())?;
        if manifest.version != 2
            || !hash(&manifest.hash)
            || manifest.files.len() != 2 + extra_images.len()
        {
            return Err(bad());
        }
        let mut combined = Sha256::new();
        let mut load = |name: String, kind: &'static str| {
            let info = manifest.files.get(&name).ok_or_else(bad)?;
            if !(1..=1048576).contains(&info.bytes) || !hash(&info.sha256) {
                return Err(bad());
            }
            let mut body = Vec::new();
            std::fs::File::open(root.join(&manifest.hash).join(&name))
                .map_err(missing)?
                .take(info.bytes as u64 + 1)
                .read_to_end(&mut body)
                .map_err(missing)?;
            if body.len() != info.bytes || format!("{:x}", Sha256::digest(&body)) != info.sha256 {
                return Err(format!("{label} browser asset checksum mismatch"));
            }
            combined.update(name.as_bytes());
            combined.update([0]);
            combined.update(info.sha256.as_bytes());
            combined.update([0]);
            Ok(Asset {
                body: Bytes::from(body),
                kind,
                etag: HeaderValue::from_str(&format!("{:?}", info.sha256)).map_err(|_| bad())?,
            })
        };
        let mut files = std::collections::HashMap::new();
        for (file, kind) in [
            (format!("{name}.js"), "text/javascript; charset=utf-8"),
            (format!("{name}.css"), "text/css; charset=utf-8"),
        ]
        .into_iter()
        .chain(
            extra_images
                .iter()
                .map(|name| (name.to_string(), "image/webp")),
        ) {
            let asset = load(file.clone(), kind)?;
            files.insert(file, asset);
        }
        if format!("{:x}", combined.finalize()) != manifest.hash {
            return Err(format!("{label} browser bundle checksum mismatch"));
        }
        Ok(Self {
            hash: manifest.hash,
            files,
        })
    }

    pub(super) fn paths(&self, name: &str) -> (String, String) {
        let dir = self.directory(name);
        (format!("{dir}/{name}.js"), format!("{dir}/{name}.css"))
    }

    pub(super) fn directory(&self, name: &str) -> String {
        format!("/_rust/client/{name}/{}", self.hash)
    }

    pub(super) fn respond(&self, version: &str, headers: &HeaderMap, file: &str) -> Response {
        if self.hash == version
            && let Some(asset) = self.files.get(file)
        {
            asset_response(asset, headers)
        } else {
            StatusCode::NOT_FOUND.into_response()
        }
    }
}
