//! メール本文の外部画像を取得する use case。
//! 設計: docs/design/2026-07-15-external-image-optin-design.md

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::context::Ctx;
use crate::error::AppError;
use crate::usecase::{Registry, Risk, UseCase};

/// 外部画像1枚の取得結果。data_uri はフロントで元URLと置換される。
#[derive(Debug, Serialize, Deserialize)]
pub struct FetchedImage {
    pub url: String,
    pub data_uri: String,
}

/// 1リクエストあたりの取得上限枚数（フロントの MAX_EXTERNAL_IMAGES と同値）。
const MAX_IMAGES: usize = 20;
/// 1枚あたりのサイズ上限（メモリ枯渇防止）。
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// 1枚あたりのタイムアウト。
const FETCH_TIMEOUT_SECS: u64 = 10;
/// リダイレクトの上限ホップ数。
const MAX_REDIRECTS: usize = 5;

/// 取得を許可する外部画像URLか検証する（設計書 2026-07-15-external-image-optin-design.md）。
/// http(s) 以外のスキームと、IPリテラルの private/loopback/link-local、localhost を拒否し、
/// メール由来URLによる内部ネットワークのプローブを防ぐ。
fn validate_image_url(url_str: &str) -> Result<reqwest::Url, AppError> {
    let url = reqwest::Url::parse(url_str)
        .map_err(|e| AppError::Validation(format!("invalid image url: {e}")))?;

    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(AppError::Validation(format!(
            "image url scheme not allowed: {}",
            url.scheme()
        )));
    }

    let host = url
        .host()
        .ok_or_else(|| AppError::Validation("image url has no host".into()))?;
    match host {
        url::Host::Ipv4(ip) => {
            if !is_public_ipv4(ip) {
                return Err(AppError::Validation(format!(
                    "image url points to non-public address: {ip}"
                )));
            }
        }
        url::Host::Ipv6(ip) => {
            if !is_public_ipv6(ip) {
                return Err(AppError::Validation(format!(
                    "image url points to non-public address: {ip}"
                )));
            }
        }
        url::Host::Domain(domain) => {
            // *.localhost もループバックに解決される（RFC 6761）。末尾のドットは同じ名前
            let name = domain.trim_end_matches('.').to_ascii_lowercase();
            if name == "localhost" || name.ends_with(".localhost") {
                return Err(AppError::Validation("image url points to localhost".into()));
            }
        }
    }
    Ok(url)
}

/// IPv4 が公開アドレスか（private/loopback/link-local/unspecified/broadcast/
/// multicast、0.0.0.0/8、CGNAT の 100.64.0.0/10 を除外）。
fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b)))
}

/// IPv6 が公開アドレスか。IPv4 を埋め込む形（射影 ::ffff:a.b.c.d・互換 ::a.b.c.d・
/// NAT64 64:ff9b::/96）は埋め込まれた IPv4 で判定し、loopback/unspecified/multicast、
/// ULA（fc00::/7）、リンクローカル（fe80::/10）、6to4（2002::/16）を除外する。
fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    if let std::net::IpAddr::V4(v4) = ip.to_canonical() {
        return is_public_ipv4(v4);
    }
    let seg = ip.segments();
    let embedded_v4 = || {
        let [.., a, b, c, d] = ip.octets();
        std::net::Ipv4Addr::new(a, b, c, d)
    };
    // IPv4 互換 ::a.b.c.d（::/96）と NAT64 64:ff9b::/96 は下位 32bit の IPv4 で判定する。
    // :: と ::1 は下の unspecified / loopback で弾く
    let ipv4_compatible = seg[..6] == [0; 6] && !ip.is_unspecified() && !ip.is_loopback();
    let nat64 = seg[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
    if ipv4_compatible || nat64 {
        return is_public_ipv4(embedded_v4());
    }
    let first = seg[0];
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        // 6to4（廃止済み）は IPv4 を埋め込んで中継させる。画像取得で正当に使う場面が無い
        || first == 0x2002)
}

/// Content-Type が data URI に安全に埋め込める画像型か検証する。
/// `image/` + 英数と `.+-` のみを許可し、非画像型と区切り文字の注入を防ぐ。
fn validate_image_content_type(content_type: &str) -> Result<String, AppError> {
    // "image/png; charset=..." のようなパラメータ部は捨てる
    let mime = content_type.split(';').next().unwrap_or("").trim();
    let Some(subtype) = mime.strip_prefix("image/") else {
        return Err(AppError::Validation(format!(
            "not an image content type: {content_type}"
        )));
    };
    if subtype.is_empty()
        || !subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'+' || b == b'-')
    {
        return Err(AppError::Validation(format!(
            "suspicious image content type: {content_type}"
        )));
    }
    Ok(mime.to_string())
}

/// 検証済み Content-Type と画像バイト列から data URI を組み立てる。
fn build_data_uri(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// 外部画像取得用の HTTP クライアント。リダイレクトの各ホップにも
/// validate_image_url を通し、検証済みURL→内部アドレスへの迂回を防ぐ。
fn build_image_client() -> Result<reqwest::Client, AppError> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        match validate_image_url(attempt.url().as_str()) {
            Ok(_) => attempt.follow(),
            Err(_) => attempt.stop(),
        }
    });
    reqwest::Client::builder()
        .redirect(policy)
        .timeout(std::time::Duration::from_secs(FETCH_TIMEOUT_SECS))
        .build()
        .map_err(|e| AppError::HttpRequest(format!("failed to build http client: {e}")))
}

/// 1枚取得して data URI 化する。検証・上限のいずれかに反したらエラー。
async fn fetch_one(client: &reqwest::Client, url_str: &str) -> Result<FetchedImage, AppError> {
    let url = validate_image_url(url_str)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::HttpRequest(format!("failed to fetch image: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::HttpRequest(format!(
            "image fetch returned status {}",
            resp.status()
        )));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mime = validate_image_content_type(&content_type)?;

    // Content-Length を信用せずチャンク読みで上限を強制する
    let mut bytes: Vec<u8> = Vec::new();
    let mut resp = resp;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AppError::HttpRequest(format!("failed to read image body: {e}")))?
    {
        if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
            return Err(AppError::Validation(format!(
                "image exceeds size limit ({MAX_IMAGE_BYTES} bytes)"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(FetchedImage {
        url: url_str.to_string(),
        data_uri: build_data_uri(&mime, &bytes),
    })
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct FetchExternalImagesInput {
    pub urls: Vec<String>,
}

/// 外部画像を取得する。CSP img-src は緩めず、Rust 側で取得して data URI に変換する。
/// 一部の失敗は全体を失敗させず、取得できた画像だけ返す。
pub struct FetchExternalImagesUseCase;

#[async_trait::async_trait]
impl UseCase for FetchExternalImagesUseCase {
    type Input = FetchExternalImagesInput;
    type Output = Vec<FetchedImage>;

    fn name(&self) -> &'static str {
        "fetch_external_images"
    }

    fn risk(&self, _input: &Self::Input, _ctx: &Ctx) -> Result<Risk, AppError> {
        // 取得すると、開封したことが送信者に伝わる。取り消せない
        Ok(Risk::Sensitive)
    }

    fn ui_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Self::Input, _ctx: &Ctx) -> Result<Self::Output, AppError> {
        fetch_images(&input.urls).await
    }
}

pub fn register_remote_image_cases(registry: &mut Registry) {
    registry.register(FetchExternalImagesUseCase);
}

async fn fetch_images(urls: &[String]) -> Result<Vec<FetchedImage>, AppError> {
    let client = build_image_client()?;
    let mut images = Vec::new();
    for url in urls.iter().take(MAX_IMAGES) {
        match fetch_one(&client, url).await {
            Ok(img) => images.push(img),
            Err(e) => {
                eprintln!("[warn] fetch_external_images: skipped {url}: {e}");
            }
        }
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fetching_is_audited_as_sensitive_without_the_urls() {
        use crate::classifier::service::{ClassifyBatches, PendingClassifications};
        use crate::state::{DbState, SyncLocks};
        use crate::usecase::{dispatch, InMemoryAuditSink};

        let db = DbState(std::sync::Mutex::new(crate::test_helpers::setup_db()));
        let (pending, batches, locks) = (
            PendingClassifications::new(),
            ClassifyBatches::new(),
            SyncLocks::new(),
        );
        let sink = InMemoryAuditSink::new();
        let ctx = Ctx::new_for_test(&db, &pending, &batches, &locks).with_audit_sink(&sink);
        let mut registry = Registry::new();
        register_remote_image_cases(&mut registry);

        // localhost は検証で弾かれるので、接続は起きない
        let out = dispatch(
            &registry,
            "fetch_external_images",
            serde_json::json!({ "urls": ["http://localhost/?user=token"] }),
            &ctx,
        )
        .await
        .expect("取得できない画像は飛ばす");

        assert_eq!(out, serde_json::json!([]));
        let entries = sink.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].risk, Risk::Sensitive);
        assert!(
            entries[0].input_summary.contains("（1 件）"),
            "{}",
            entries[0].input_summary
        );
        assert!(!entries[0].input_summary.contains("token"));
    }

    // --- validate_image_url ---

    #[test]
    fn test_allows_public_http_and_https() {
        assert!(validate_image_url("https://example.com/a.png").is_ok());
        assert!(validate_image_url("http://example.com/a.png").is_ok());
        assert!(validate_image_url("https://93.184.216.34/a.png").is_ok());
    }

    #[test]
    fn test_rejects_non_http_schemes() {
        for url in [
            "file:///etc/passwd",
            "ftp://example.com/a.png",
            "data:image/png;base64,AAAA",
            "com.haiso666.pigeon://oauth/callback",
        ] {
            assert!(validate_image_url(url).is_err(), "{url} should be rejected");
        }
    }

    #[test]
    fn test_rejects_private_and_loopback_addresses() {
        for url in [
            "http://127.0.0.1/a.png",
            "http://localhost/a.png",
            "http://LOCALHOST/a.png",
            "http://10.0.0.1/a.png",
            "http://192.168.1.1/a.png",
            "http://172.16.0.1/a.png",
            "http://169.254.169.254/latest/meta-data", // リンクローカル（クラウドメタデータ）
            "http://0.0.0.0/a.png",
            "http://[::1]/a.png",
        ] {
            assert!(validate_image_url(url).is_err(), "{url} should be rejected");
        }
    }

    #[test]
    fn test_rejects_non_public_ipv6_and_ipv4_ranges() {
        for url in [
            "http://[::ffff:127.0.0.1]/a.png", // IPv4 射影（ループバック）
            "http://[::ffff:10.0.0.1]/a.png",  // IPv4 射影（プライベート）
            "http://[::]/a.png",
            "http://[fc00::1]/a.png",      // ULA
            "http://[fd12:3456::1]/a.png", // ULA
            "http://[fe80::1]/a.png",      // リンクローカル
            "http://[ff02::1]/a.png",      // マルチキャスト
            "http://100.64.0.1/a.png",     // CGNAT 共有アドレス
            "http://0.1.2.3/a.png",        // 0.0.0.0/8
            "http://224.0.0.1/a.png",      // マルチキャスト
        ] {
            assert!(validate_image_url(url).is_err(), "{url} should be rejected");
        }
    }

    #[test]
    fn test_rejects_ipv6_forms_that_embed_an_ipv4_address() {
        // IPv4 互換 ::a.b.c.d・NAT64 64:ff9b::/96・6to4 2002::/16 は IPv4 を埋め込む。
        // NAT64 環境ではゲートウェイ経由で内部の IPv4 に届く
        for url in [
            "http://[::127.0.0.1]/a.png",
            "http://[::10.0.0.1]/a.png",
            "http://[64:ff9b::7f00:1]/a.png",
            "http://[64:ff9b::a00:1]/a.png",
            "http://[2002:7f00:1::]/a.png",
        ] {
            assert!(validate_image_url(url).is_err(), "{url} should be rejected");
        }
    }

    #[test]
    fn test_rejects_localhost_subdomains() {
        // *.localhost はループバックに解決される（RFC 6761）
        for url in [
            "http://foo.localhost/a.png",
            "http://A.LocalHost/a.png",
            "http://localhost./a.png",
        ] {
            assert!(validate_image_url(url).is_err(), "{url} should be rejected");
        }
    }

    #[test]
    fn test_allows_public_ipv6() {
        assert!(validate_image_url("https://[2606:4700:4700::1111]/a.png").is_ok());
        assert!(validate_image_url("https://notlocalhost.example/a.png").is_ok());
    }

    // --- validate_image_content_type ---

    #[test]
    fn test_accepts_common_image_types() {
        assert_eq!(
            validate_image_content_type("image/png").unwrap(),
            "image/png"
        );
        assert_eq!(
            validate_image_content_type("image/svg+xml; charset=utf-8").unwrap(),
            "image/svg+xml"
        );
    }

    #[test]
    fn test_rejects_non_image_types() {
        for ct in ["text/html", "application/octet-stream", "", "image/"] {
            assert!(validate_image_content_type(ct).is_err(), "{ct}");
        }
    }

    #[test]
    fn test_rejects_content_type_with_injection_characters() {
        // data URI の区切り文字（; , 空白等）をサブタイプに含む型は拒否する
        for ct in ["image/png;base64", "image/png,x", "image/a b"] {
            let result = validate_image_content_type(ct);
            if let Ok(mime) = result {
                // パラメータ部として捨てられた場合は許容（"image/png;base64" → "image/png"）
                assert!(
                    mime.strip_prefix("image/").is_some_and(|s| s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))),
                    "{ct} must not leak separators: {mime}"
                );
            }
        }
    }

    // --- build_data_uri ---

    #[test]
    fn test_builds_base64_data_uri() {
        assert_eq!(
            build_data_uri("image/png", &[0x89, 0x50]),
            "data:image/png;base64,iVA="
        );
    }
}
