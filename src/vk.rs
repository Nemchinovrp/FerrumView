use anyhow::{Context, Result, ensure};
use axum::http::Uri;
use serde_json::Value;
use std::process::Stdio;
use tokio::process::Command;

const PLAYER_URL: &str = "https://vk.com/al_video.php";
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36";

pub async fn fresh_url(video: &str) -> Result<String> {
    let output = Command::new("curl")
        .args([
            "--silent",
            "--fail",
            "--compressed",
            "--connect-timeout",
            "8",
            "--max-time",
            "30",
            "--max-filesize",
            "2097152",
            "--user-agent",
            USER_AGENT,
            "--referer",
            PLAYER_URL,
            "--header",
            "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            "--header",
            "Accept-Language: en-us,en;q=0.5",
            "--header",
            "Sec-Fetch-Mode: navigate",
            "--header",
            "X-Requested-With: XMLHttpRequest",
            "--data-urlencode",
            "act=show",
            "--data-urlencode",
            &format!("video={video}"),
            "--data-urlencode",
            "al=1",
            PLAYER_URL,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("Не удалось запустить curl для VK Видео")?;
    ensure!(output.status.success(), "VK Видео не отвечает");
    // VK can return Windows-1251. The fields and CDN URLs we use are ASCII.
    let response: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout))
        .map_err(|_| anyhow::anyhow!("Плеер VK вернул некорректный ответ"))?;
    live_playlist(&response).map(str::to_owned)
}

fn live_playlist(response: &Value) -> Result<&str> {
    let payload = &response["payload"];
    let options = payload[1]
        .as_array()
        .and_then(|parts| parts.last())
        .context("Публичная трансляция VK недоступна")?;
    ensure!(
        (payload[0] == 0 || payload[0].as_str() == Some("0"))
            && options["mvData"]["is_active_live"] == 1,
        "Трансляция VK сейчас не в эфире"
    );
    let url = options["player"]["params"][0]["hls_live"]
        .as_str()
        .context("VK Видео не предоставило HLS-поток")?;
    let uri: Uri = url
        .parse()
        .map_err(|_| anyhow::anyhow!("Плеер VK вернул некорректный адрес видео"))?;
    let host = uri.host().unwrap_or_default();
    ensure!(
        uri.scheme_str() == Some("https")
            && uri
                .authority()
                .is_some_and(|authority| authority.as_str() == host)
            && (host.ends_with(".okcdn.ru") || host.ends_with(".vkvideo.ru"))
            && uri.path().ends_with(".m3u8"),
        "Плеер VK вернул неожиданный адрес видео"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_only_live_hls_from_the_provider_cdn() {
        let response = |active, url| {
            json!({"payload": [0, ["", {
                "mvData": {"is_active_live": active},
                "player": {"params": [{"hls_live": url}]}
            }]]})
        };
        let url = "https://vkvsd60.okcdn.ru/hls/live/video.m3u8";
        assert_eq!(live_playlist(&response(1, url)).unwrap(), url);
        assert!(live_playlist(&response(0, url)).is_err());
        assert!(
            live_playlist(&response(
                1,
                "https://vkvsd60.okcdn.ru.example.org/video.m3u8"
            ))
            .is_err()
        );
    }
}
