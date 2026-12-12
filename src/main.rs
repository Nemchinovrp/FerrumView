mod dsi;
mod inspect;
mod relay;
mod vk;
mod weacom;

use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, http::header, response::Html, routing::get};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct Config {
    stream_url: String,
    relays: relay::Relays,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_default();
    if first == "--inspect" {
        let url = args
            .next()
            .context("usage: ferrumview --inspect <hls-url>")?;
        return tokio::task::spawn_blocking(move || inspect::run(&url)).await?;
    }

    let relays = relay::Relays::new().await?;
    let app = Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../static/index.html")) }),
        )
        .route("/api/config", get(config))
        .route("/api/irkutsk", get(irkutsk))
        .route("/api/omsk", get(omsk))
        .route("/relay/{id}/{name}", get(relay::serve))
        .route("/relay/{id}/status", get(relay::status))
        .with_state(Config {
            stream_url: first,
            relays: relays.clone(),
        });
    let bind_addr =
        std::env::var("FERRUMVIEW_BIND").unwrap_or_else(|_| "127.0.0.1:6523".to_owned());
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    tracing::info!("Open http://127.0.0.1:6523 in your browser");
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    relays.shutdown().await;
    result?;
    Ok(())
}

#[derive(Serialize)]
struct Camera {
    name: String,
    url: String,
}

#[derive(Serialize)]
struct CameraConfig {
    stream_url: String,
    cameras: Vec<Camera>,
    features: Features,
}

#[derive(Serialize)]
struct Features {
    irkutsk: bool,
    omsk: bool,
}

async fn feature_enabled(name: &str) -> bool {
    let Ok(contents) = tokio::fs::read_to_string("features.properties").await else {
        return false;
    };
    contents
        .lines()
        .find_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            (key.trim() == name).then(|| value.trim().eq_ignore_ascii_case("true"))
        })
        .unwrap_or(false)
}

#[derive(Deserialize)]
struct OmskSource {
    name: String,
    embed: String,
    #[serde(flatten)]
    source: OmskProvider,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum OmskProvider {
    Vk(String),
    Ivideon(String),
}

#[derive(Serialize)]
struct OmskCamera {
    #[serde(flatten)]
    camera: Camera,
    embed: String,
}

async fn omsk(State(config): State<Config>) -> impl axum::response::IntoResponse {
    let catalog: Vec<OmskSource> = serde_json::from_str(include_str!("omsk-cameras.json"))
        .expect("valid built-in Omsk camera catalog");
    let mut cameras = Vec::with_capacity(catalog.len());
    for OmskSource {
        name,
        embed,
        source,
    } in catalog
    {
        let url = match source {
            OmskProvider::Vk(video) => config.relays.vk_url(video).await,
            OmskProvider::Ivideon(camera) => {
                config
                    .relays
                    .buffered_url(&format!(
                        "https://openapi-alpha.ivideon.com/cameras/{camera}/live_stream?op=GET&access_token=public&q=2&video_codecs=h264&format=hls"
                    ))
                    .await
            }
        };
        cameras.push(OmskCamera {
            camera: Camera { name, url },
            embed,
        });
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(cameras))
}

async fn irkutsk(State(config): State<Config>) -> impl axum::response::IntoResponse {
    // Keep WEACOM's page breaks and camera order. Only playlist requests start a relay.
    let mut pages = Vec::new();
    for page in include_str!("irkutsk-cameras.tsv").trim_end().split("\n\n") {
        let mut cameras = Vec::new();
        for (camera_id, name) in page.lines().filter_map(|line| line.split_once('\t')) {
            cameras.push(Camera {
                name: name.into(),
                url: config.relays.weacom_url(camera_id).await,
            });
        }
        pages.push(cameras);
    }
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(pages),
    )
}

fn parse_cameras(contents: &str) -> Result<Vec<Camera>> {
    contents
        .trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            Some((|| {
                let (name, url) = line
                    .split_once('|')
                    .with_context(|| format!("Строка {}: ожидается Название | URL", index + 1))?;
                let (name, url) = (name.trim(), url.trim());
                let uri: axum::http::Uri = url
                    .split('#')
                    .next()
                    .unwrap_or(url)
                    .parse()
                    .with_context(|| format!("Строка {}: некорректный URL", index + 1))?;
                anyhow::ensure!(
                    !name.is_empty()
                        && matches!(uri.scheme_str(), Some("http" | "https"))
                        && uri.host().is_some(),
                    "Строка {}: нужны название и HTTP(S) URL",
                    index + 1
                );
                Ok(Camera {
                    name: name.to_owned(),
                    url: url.to_owned(),
                })
            })())
        })
        .collect()
}

fn expand_stream_tokens(contents: &str, env: &str) -> Result<String> {
    let mut values = std::collections::HashMap::new();
    for (index, line) in env.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .with_context(|| format!(".streams.env, строка {}: ожидается KEY=value", index + 1))?;
        let value = value.trim();
        let value = value
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .or_else(|| value.strip_prefix('"').and_then(|v| v.strip_suffix('"')))
            .unwrap_or(value);
        anyhow::ensure!(
            !value.is_empty() && !value.chars().any(char::is_whitespace),
            ".streams.env, строка {}: пустое или некорректное значение",
            index + 1
        );
        anyhow::ensure!(
            values.insert(key.trim(), value).is_none(),
            ".streams.env, строка {}: повторяющийся ключ",
            index + 1
        );
    }
    let mut output = String::new();
    for (index, line) in contents.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            output.push_str(line);
            output.push('\n');
            continue;
        }
        let mut rest = line;
        while let Some((before, after)) = rest.split_once("${") {
            output.push_str(before);
            let (key, tail) = after
                .split_once('}')
                .with_context(|| format!("Строка {}: незакрытая переменная токена", index + 1))?;
            let value = values.get(key).with_context(|| {
                format!(
                    "Строка {}: переменная отсутствует в .streams.env",
                    index + 1
                )
            })?;
            output.push_str(value);
            rest = tail;
        }
        output.push_str(rest);
        output.push('\n');
    }
    Ok(output)
}

async fn config(
    State(config): State<Config>,
) -> Result<
    (
        [(axum::http::HeaderName, &'static str); 1],
        Json<CameraConfig>,
    ),
    (axum::http::StatusCode, String),
> {
    let result = async {
        let contents = match tokio::fs::read_to_string("newbwccamers.txt").await {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => anyhow::bail!("Не удалось прочитать newbwccamers.txt"),
        };
        let env = if contents.contains("${") {
            tokio::fs::read_to_string(".streams.env")
                .await
                .context("Не удалось прочитать .streams.env")?
        } else {
            String::new()
        };
        let mut cameras = parse_cameras(&expand_stream_tokens(&contents, &env)?)?;
        match tokio::fs::read_to_string("dsi-cameras.txt").await {
            Ok(contents) => {
                let accounts = dsi::parse_cameras(&contents)?;
                if !accounts.is_empty() {
                    cameras.retain(|camera| !relay::is_dsi(&camera.url));
                    for (name, id) in accounts {
                        cameras.push(Camera {
                            name,
                            url: config.relays.account_url(id).await,
                        });
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => anyhow::bail!("Не удалось прочитать dsi-cameras.txt"),
        }
        for camera in &mut cameras {
            camera.url = config.relays.buffered_url(&camera.url).await;
        }
        let stream_url = config.relays.local_url(&config.stream_url).await;
        Ok((
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(CameraConfig {
                stream_url,
                cameras,
                features: Features {
                    irkutsk: feature_enabled("features.irkutsk").await,
                    omsk: feature_enabled("features.omsk").await,
                },
            }),
        ))
    }
    .await;
    result.map_err(|error: anyhow::Error| {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            error.to_string(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_tokens_expand_without_losing_url_parameters() {
        let source = "Двор | https://example.com/index.m3u8?token=${CAMERA_TOKEN}&x=1#video=copy";
        let expanded = expand_stream_tokens(source, "# tokens\nCAMERA_TOKEN='abc=def'\n").unwrap();
        let cameras = parse_cameras(&expanded).unwrap();
        assert_eq!(
            cameras[0].url,
            "https://example.com/index.m3u8?token=abc=def&x=1#video=copy"
        );
        assert!(expand_stream_tokens(source, "").is_err());
        assert!(expand_stream_tokens(source, "CAMERA_TOKEN=\n").is_err());
        assert!(expand_stream_tokens(source, "CAMERA_TOKEN=a\nCAMERA_TOKEN=b").is_err());
        let error = expand_stream_tokens(
            "Двор | https://example.com/secret?token=${MISSING}",
            "TOKEN=secret",
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains("secret"));
        assert!(expand_stream_tokens("Двор | ${UNCLOSED", "").is_err());
    }

    #[test]
    fn camera_file_preserves_urls_and_ignores_comments() {
        let cameras = parse_cameras("\u{feff}# Камеры\n\n Двор | https://example.com/live.m3u8?token=a=b&x=1#video=copy\r\n").unwrap();
        assert_eq!(cameras.len(), 1);
        assert_eq!(cameras[0].name, "Двор");
        assert_eq!(
            cameras[0].url,
            "https://example.com/live.m3u8?token=a=b&x=1#video=copy"
        );
    }

    #[test]
    fn invalid_camera_reports_line_without_exposing_url() {
        for line in [
            "Название без ссылки",
            " | https://example.com",
            "Двор | javascript:secret",
            "Двор | https://",
        ] {
            let error = parse_cameras(&format!("# header\n{line}"))
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains("Строка 2"));
            assert!(!error.contains("secret"));
        }
    }
}
