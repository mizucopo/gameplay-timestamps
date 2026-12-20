//! WebKitGTK cannot stream Tauri asset URLs from an unpackaged Linux binary.
//! On macOS, truncated asset ranges can leave WebKit without video or audio tracks.
use std::{
    fs::File,
    io,
    net::Ipv4Addr,
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Result, anyhow};
use axum::{
    Router,
    body::Body,
    extract::{Path as RoutePath, Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::stream;
use http_range::HttpRange;
use tauri::async_runtime;
use uuid::Uuid;

#[derive(Clone)]
struct Selection {
    token: String,
    file: Arc<File>,
    length: u64,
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
                eprintln!("Preview server failed: {error}");
            }
        });
        Ok(Self { state, server })
    }

    pub fn select(&self, path: &Path, file: File) -> Result<String> {
        let length = file.metadata()?.len();
        let token = Uuid::new_v4().to_string();
        let mut selection = self
            .state
            .selection
            .lock()
            .map_err(|_| anyhow!("動画の状態を更新できません"))?;
        let url = format!("http://{}/preview/{token}", self.state.authority);
        *selection = Some(Selection {
            token,
            file: Arc::new(file),
            length,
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
    let length = selected.length;
    let mut response = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, selected.mime.as_ref());
    let range = if let Some(value) = request.headers().get(header::RANGE) {
        let ranges = HttpRange::parse_bytes(value.as_bytes(), length).unwrap_or_default();
        let [range] = ranges.as_slice() else {
            return unsatisfiable(length);
        };
        if range.length == 0 {
            return unsatisfiable(length);
        }
        let end = range.start + range.length - 1;
        response = response.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {}-{end}/{length}", range.start),
        );
        *range
    } else {
        HttpRange { start: 0, length }
    };
    response
        .header(header::CONTENT_LENGTH, range.length)
        .body(if request.method() == Method::HEAD {
            Body::empty()
        } else {
            stream_range(selected.file, range)
        })
        .expect("valid preview headers")
}

fn unsatisfiable(length: u64) -> Response {
    (
        StatusCode::RANGE_NOT_SATISFIABLE,
        [(header::CONTENT_RANGE, format!("bytes */{length}"))],
    )
        .into_response()
}

fn stream_range(file: Arc<File>, range: HttpRange) -> Body {
    // The file may have been replaced at its original path. Read by offset
    // from the pinned handle so overlapping seeks never share a cursor.
    let end = range.start + range.length;
    Body::from_stream(stream::try_unfold(
        (file, range.start),
        move |(file, offset)| async move {
            if offset == end {
                return Ok::<_, io::Error>(None);
            }
            let size = (end - offset).min(64 * 1024);
            tokio::task::spawn_blocking(move || {
                let mut chunk = vec![0; size as usize];
                file.read_exact_at(&mut chunk, offset)?;
                Ok(Some((chunk, (file, offset + size))))
            })
            .await?
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn preview_streams_large_headers_and_seeks_beyond_two_gib() -> Result<()> {
        // Keep this sparse. The MP4 index can span multiple reads, while a
        // seek near the end of a long recording needs a 64-bit offset.
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("録画 01.mp4");
        let file = File::create(&path)?;
        let index = vec![42; 2 * 1024 * 1024 + 1];
        file.write_all_at(&index, 0)?;
        let offset = 1_u64 << 31;
        file.write_all_at(b"tail", offset)?;
        let length = offset + 4;
        let preview = Preview::start()?;
        let client = reqwest::blocking::Client::builder().no_proxy().build()?;
        let url = preview.select(&path, File::open(&path)?)?;

        let header = client
            .get(&url)
            .header(header::RANGE, format!("bytes=0-{}", index.len() - 1))
            .send()?;
        assert_eq!(header.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(header.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(header.content_length(), Some(index.len() as u64));
        let tail = client
            .get(&url)
            .header(header::RANGE, format!("bytes={offset}-"))
            .send()?;
        assert_eq!(
            tail.headers()[header::CONTENT_RANGE],
            format!("bytes {offset}-{}/{length}", length - 1)
        );
        assert_eq!(tail.text()?, "tail");
        assert_eq!(header.bytes()?.as_ref(), index);

        let invalid = client
            .get(url)
            .header(header::RANGE, format!("bytes={length}-"))
            .send()?;
        assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            invalid.headers()[header::CONTENT_RANGE],
            format!("bytes */{length}")
        );
        Ok(())
    }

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
        let metadata = client.head(&second_url).send()?;
        assert_eq!(metadata.status(), StatusCode::OK);
        assert_eq!(metadata.headers()[header::CONTENT_LENGTH], "16");
        assert_eq!(metadata.headers()[header::CONTENT_TYPE], "video/webm");
        assert_eq!(client.get(second_url).send()?.text()?, "second recording");
        Ok(())
    }
}
