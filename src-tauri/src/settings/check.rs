use std::{
    io::{BufReader, Read},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{
    blocking::{Client, RequestBuilder},
    header::HeaderValue,
    redirect::Policy,
};
use serde_json::Value;

use super::{Field, ModelOverrides, SettingField, Settings, VideoTools, tool_path};

impl Settings {
    pub fn check(&self, field: SettingField, value: Option<String>) -> Result<String> {
        match field {
            SettingField::FfmpegPath | SettingField::FfprobePath => {
                check_tool(field, value.as_deref())
            }
            SettingField::AnalysisKey => Api::Analysis(self.lookup()?).check(),
            SettingField::GeminiKey | SettingField::BraveKey => {
                // Snapshot the saved key. Do not hold the settings lock during network I/O.
                let api = {
                    let mut known = self.lock()?;
                    let store = self.store()?;
                    let mut read = self.operation_keys(&store);
                    if field == SettingField::GeminiKey {
                        Api::Gemini(
                            read(Field::Gemini, &mut known.gemini)?
                                .context("Gemini API キーを入力してください")?,
                        )
                    } else {
                        Api::Brave(
                            read(Field::Brave, &mut known.brave)?
                                .context("Brave Search API キーを入力してください")?,
                        )
                    }
                };
                api.check()
            }
            _ => bail!("実行ファイルまたは API キーを指定してください"),
        }
    }
}

fn check_tool(field: SettingField, value: Option<&str>) -> Result<String> {
    let path = value.filter(|path| !path.trim().is_empty());
    let source = if path.is_some() {
        "指定パス"
    } else {
        "自動検出"
    };
    let mut tools = VideoTools::default();
    let (name, version) = if field == SettingField::FfmpegPath {
        tools.ffmpeg = path
            .map(|p| tool_path(p, "FFmpeg", "ffprobe"))
            .transpose()
            .context(source)?;
        ("FFmpeg", tools.ffmpeg_version())
    } else {
        tools.ffprobe = path
            .map(|p| tool_path(p, "ffprobe", "ffmpeg"))
            .transpose()
            .context(source)?;
        ("ffprobe", tools.ffprobe_version())
    };
    Ok(format!(
        "{source}で {name} {} を実行できました",
        version.context(source)?
    ))
}

enum Api {
    Analysis(ModelOverrides),
    Gemini(String),
    Brave(String),
}

impl Api {
    fn request(&self) -> Result<RequestBuilder> {
        let builder = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10));
        let client = match self {
            Self::Analysis(_) => builder.no_proxy(),
            _ => builder.https_only(true),
        }
        .build()
        .map_err(|_| anyhow!("API への接続を準備できません"))?;

        match self {
            Self::Analysis(model) => {
                let mut request = client.get(model.models_url()?);
                if let Some(key) = &model.api_key {
                    request = request.bearer_auth(key);
                }
                Ok(request)
            }
            Self::Gemini(key) => Ok(client
                .get("https://generativelanguage.googleapis.com/v1beta/models?pageSize=1")
                .header("x-goog-api-key", secret(key)?)),
            Self::Brave(key) => Ok(client
                .get("https://api.search.brave.com/res/v1/web/search?q=brave&count=1")
                .header("X-Subscription-Token", secret(key)?)),
        }
    }

    fn check(&self) -> Result<String> {
        // Never surface request details or raw response bodies, which may echo the key.
        let response = self.request()?.send().map_err(|error| {
            if error.is_timeout() {
                anyhow!("API への接続がタイムアウトしました")
            } else {
                anyhow!("API に接続できません。接続先と通信状態を確認してください")
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            let reason = match status.as_u16() {
                400 | 401 | 403 | 422 => "API キーとアクセス権を確認してください",
                429 => "API の利用上限に達しました",
                _ => "API への接続に失敗しました",
            };
            bail!("{reason}（HTTP {status}）");
        }
        let body: Value = serde_json::from_reader(BufReader::new(response.take(1024 * 1024)))
            .map_err(|_| anyhow!("API の応答を読み取れません"))?;
        let valid = match self {
            Self::Analysis(_) => body["data"].is_array(),
            Self::Gemini(_) => body["models"].is_array(),
            Self::Brave(_) => body["query"].is_object(),
        };
        ensure!(valid, "API の応答形式が正しくありません");
        Ok(match self {
            Self::Analysis(model) if model.api_key.is_none() => "API キーなしで接続できました",
            _ => "接続できました",
        }
        .into())
    }
}

fn secret(key: &str) -> Result<HeaderValue> {
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "API キーの形式が無効です"
    );
    let mut header = HeaderValue::from_str(key).map_err(|_| anyhow!("API キーの形式が無効です"))?;
    header.set_sensitive(true);
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, Write},
        net::TcpListener,
    };

    #[cfg(unix)]
    #[test]
    fn explicit_checks_only_run_version_and_leave_saved_paths_untouched() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let settings = Settings::new(dir.path().into(), "test".into());
        let wrapper = dir.path().join("custom tool");
        let path = wrapper.to_str().unwrap().to_owned();
        for (field, other, tool) in [
            (
                SettingField::FfmpegPath,
                SettingField::FfprobePath,
                "ffmpeg",
            ),
            (
                SettingField::FfprobePath,
                SettingField::FfmpegPath,
                "ffprobe",
            ),
        ] {
            fs::write(
                &wrapper,
                format!(
                    r#"#!/bin/sh
[ "$#" -eq 1 ] && [ "$1" = "-version" ] || exit 1
echo '{tool} version 7.0 test'
"#
                ),
            )?;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
            let message = settings.check(field, Some(path.clone()))?;
            assert!(message.contains("指定パス") && message.contains("7.0"));
            assert!(settings.check(other, Some(path.clone())).is_err());
            fs::write(
                &wrapper,
                format!("#!/bin/sh\necho '{tool} version 7.0'\nexit 42\n"),
            )?;
            let failure = settings.check(field, Some(path.clone())).unwrap_err();
            assert!(format!("{failure:#}").contains("42"));
        }
        assert!(!settings.path.exists());
        Ok(())
    }

    #[test]
    fn external_checks_send_only_fixed_get_requests_with_keys_in_headers() -> Result<()> {
        for (api, url, header) in [
            (
                Api::Gemini("test-key".into()),
                "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1",
                "x-goog-api-key",
            ),
            (
                Api::Brave("test-key".into()),
                "https://api.search.brave.com/res/v1/web/search?q=brave&count=1",
                "x-subscription-token",
            ),
        ] {
            let request = api.request()?.build()?;
            assert_eq!(request.method(), "GET");
            assert_eq!(request.url().as_str(), url);
            assert!(request.body().is_none());
            assert_eq!(request.headers()[header], "test-key");
            assert!(request.headers()[header].is_sensitive());
        }
        Ok(())
    }

    #[test]
    fn analysis_checks_only_request_model_metadata_and_sanitize_errors() -> Result<()> {
        let remote = Api::Analysis(ModelOverrides {
            api_base: Some("https://example.org/v1".into()),
            ..Default::default()
        });
        assert!(remote.request().is_err());
        for (status, body) in [
            ("200 OK", r#"{"data":[]}"#),
            ("200 OK", "test-key"),
            ("403 Forbidden", "test-key"),
            ("302 Found", "test-key"),
        ] {
            let server = TcpListener::bind("127.0.0.1:0")?;
            let api = Api::Analysis(ModelOverrides {
                api_base: Some(format!("http://{}/custom/v1", server.local_addr()?)),
                model: Some("already-set".into()),
                api_key: Some("test-key".into()),
            });
            let worker = std::thread::spawn(move || -> Result<()> {
                let (mut connection, _) = server.accept()?;
                let mut lines = BufReader::new(&connection).lines();
                assert_eq!(lines.next().unwrap()?, "GET /custom/v1/models HTTP/1.1");
                let mut authorized = false;
                for line in lines {
                    let line = line?;
                    if line.is_empty() {
                        break;
                    }
                    authorized |= line.eq_ignore_ascii_case("Authorization: Bearer test-key");
                }
                assert!(authorized);
                write!(
                    connection,
                    "HTTP/1.1 {status}\r\nLocation: /redirect\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )?;
                Ok(())
            });
            let result = api.check();
            worker.join().unwrap()?;
            if body == "test-key" {
                let message = format!("{:#}", result.unwrap_err());
                assert!(!message.contains("test-key"));
                if status != "200 OK" {
                    assert!(message.contains(status));
                }
            } else {
                result?;
            }
        }
        Ok(())
    }
}
