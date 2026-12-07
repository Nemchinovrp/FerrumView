use anyhow::{Context, Result, ensure};
use axum::http::Uri;
use std::process::Stdio;
use tokio::process::Command;

pub async fn fresh_url(camera_id: &str) -> Result<String> {
    let output = Command::new("curl")
        .args([
            "--silent",
            "--fail",
            "--connect-timeout",
            "8",
            "--max-time",
            "20",
            "--max-filesize",
            "2097152",
        ])
        .arg(format!("https://weacom.ru/cams/view/{camera_id}"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("Не удалось запустить curl для WEACOM")?;
    ensure!(output.status.success(), "Страница камеры WEACOM недоступна");
    let html = String::from_utf8_lossy(&output.stdout);
    player_url(&html, camera_id)
}

fn player_url(html: &str, camera_id: &str) -> Result<String> {
    let source = html
        .split_once("window.__camPlayer = new Playerjs({")
        .and_then(|(_, script)| script.split_once("</script>"))
        .and_then(|(script, _)| {
            script
                .lines()
                .find_map(|line| line.trim_start().strip_prefix("file:"))
        })
        .context("На странице WEACOM не найден адрес видео")?;
    let url: String = serde_json::from_str(source.trim().trim_end_matches(','))
        .map_err(|_| anyhow::anyhow!("Плеер WEACOM вернул некорректный адрес видео"))?;
    let uri: Uri = url
        .parse()
        .map_err(|_| anyhow::anyhow!("Плеер WEACOM вернул некорректный адрес видео"))?;
    let host = uri.host().unwrap_or_default();
    let is_weacom_host = host
        .strip_prefix("cctv")
        .and_then(|host| host.strip_suffix(".weacom.ru"))
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    let authority = uri
        .authority()
        .map(|value| value.as_str())
        .unwrap_or_default();
    let is_weacom_stream =
        is_weacom_host && authority == host && uri.path().ends_with("/video.m3u8");
    let is_partner_stream = match camera_id {
        "dzhambula" => {
            authority == "vision.baikal-telecom.net" && uri.path().ends_with("/index.m3u8")
        }
        "camera01" | "camera02" | "camera03" => {
            authority == "cctv1.dreamnet.su:8090" && uri.path().ends_with("/playlist.m3u8")
        }
        _ => false,
    };
    ensure!(
        uri.scheme_str() == Some("https") && (is_weacom_stream || is_partner_stream),
        "Плеер WEACOM вернул неожиданный адрес видео"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_escaped_player_url_and_rejects_other_hosts_without_exposing_token() {
        let html = |host: &str| {
            format!(
                r#"<script>
window.__camPlayer = new Playerjs({{
    file: "https:\/\/{host}\/camera\/video.m3u8?token=sample",
}});
</script>"#
            )
        };
        assert_eq!(
            player_url(&html("cctv4.weacom.ru"), "argunova13").unwrap(),
            "https://cctv4.weacom.ru/camera/video.m3u8?token=sample"
        );
        for host in ["cctv4.weacom.ru.example.net", "user@cctv4.weacom.ru"] {
            let error = player_url(&html(host), "argunova13").unwrap_err();
            assert!(!error.to_string().contains("sample"));
        }
    }

    #[test]
    fn partner_sources_are_limited_to_their_catalog_entries() {
        for (camera, url) in [
            (
                "dzhambula",
                "https://vision.baikal-telecom.net/cam/index.m3u8",
            ),
            (
                "camera01",
                "https://cctv1.dreamnet.su:8090/cam/hls/playlist.m3u8",
            ),
        ] {
            let html =
                format!("window.__camPlayer = new Playerjs({{\nfile: {url:?},\n}});</script>");
            assert_eq!(player_url(&html, camera).unwrap(), url);
            assert!(player_url(&html, "argunova13").is_err());
        }
    }
}
