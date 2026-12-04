//! WebKitGTK cannot stream Tauri asset URLs from an unpackaged Linux binary.
use std::{
    fs::File,
    net::Ipv4Addr,
    os::fd::AsRawFd,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Result, anyhow};
use axum::{
    Router,
    body::Body,
    extract::{Path as RoutePath, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use tauri::async_runtime;
use tower_http::services::ServeFile;
use uuid::Uuid;

#[derive(Clone)]
struct Selection {
    token: String,
    file: Arc<File>,
    mime: mime_guess::Mime,
}

#[derive(Clone)]
struct PreviewState {
    authority: String,
    selection: Arc<Mutex<Option<Selection>>>,
}

pub struct Preview {
    state: PreviewState,
    server: async_runtime::JoinHandle<()>,
}

impl Preview {
    pub fn start() -> Result<Self> {
        let listener =
            async_runtime::block_on(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
        let state = PreviewState {
            authority: listener.local_addr()?.to_string(),
            selection: Arc::default(),
        };
        let router = Router::new()
            .route("/preview/{token}", get(serve))
            .with_state(state.clone());
        let server = async_runtime::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                eprintln!("Linux preview server failed: {error}");
            }
        });
        Ok(Self { state, server })
    }

    pub fn select(&self, path: &Path, file: File) -> Result<String> {
        let file = Arc::new(file);
        let token = Uuid::new_v4().to_string();
        let mut selection = self
            .state
            .selection
            .lock()
            .map_err(|_| anyhow!("動画の状態を更新できません"))?;
        let url = format!("http://{}/preview/{token}", self.state.authority);
        *selection = Some(Selection {
            token,
            file,
            mime: mime_guess::from_path(path).first_or_octet_stream(),
        });
        Ok(url)
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(
    State(state): State<PreviewState>,
    RoutePath(token): RoutePath<String>,
    request: Request,
) -> Response {
    if request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        != Some(state.authority.as_str())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let selected = {
        let Ok(selection) = state.selection.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(selected) = selection
            .as_ref()
            .filter(|selected| selected.token == token)
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        selected.clone()
    };
    // Reopen the pinned inode so each range has its own cursor. The recording's
    // path could have been replaced since the user selected it.
    let descriptor = format!("/proc/self/fd/{}", selected.file.as_raw_fd());
    let mut response = match ServeFile::new_with_mime(descriptor, &selected.mime)
        .try_call(request)
        .await
    {
        Ok(response) => response.map(Body::new),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn preview_serves_byte_ranges_only_for_the_current_selection() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("first.mp4");
        let second = directory.path().join("second.webm");
        fs::write(&first, b"first recording")?;
        fs::write(&second, b"second recording")?;
        let preview = Preview::start()?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;

        let first_url = preview.select(&first, File::open(&first)?)?;
        fs::rename(&first, directory.path().join("moved.mp4"))?;
        symlink(&second, &first)?;
        let partial = client
            .get(&first_url)
            .header(header::RANGE, "bytes=6-14")
            .send()?;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers()[header::CONTENT_RANGE], "bytes 6-14/15");
        assert_eq!(partial.text()?, "recording");

        let second_url = preview.select(&second, File::open(&second)?)?;
        assert_eq!(
            client.get(first_url).send()?.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            client
                .get(&second_url)
                .header(header::HOST, "other.invalid")
                .send()?
                .status(),
            StatusCode::NOT_FOUND,
        );
        let metadata = client.head(second_url).send()?;
        assert_eq!(metadata.status(), StatusCode::OK);
        assert_eq!(metadata.headers()[header::CONTENT_LENGTH], "16");
        assert_eq!(metadata.headers()[header::CONTENT_TYPE], "video/webm");
        Ok(())
    }
}
