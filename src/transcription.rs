//! Aliyun's short-sentence speech recognition for completed WAV captures.
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::{
    Client, RequestBuilder, Response, StatusCode,
    header::{CONTENT_TYPE, HeaderValue},
};
use serde::Deserialize;

const TOKEN_ENDPOINT: &str = "https://nls-meta.cn-shanghai.aliyuncs.com/";
const RECOGNITION_ENDPOINT: &str = "https://nls-gateway-cn-shanghai.aliyuncs.com/stream/v1/asr";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const TOKEN_REFRESH_MARGIN_SECS: i64 = 60;
const WAV_HEADER_BYTES: usize = 44;
const MAX_PCM_BYTES: usize = 60 * 16_000 * 2;
const MAX_RESPONSE_BYTES: usize = 2_000_000;
const AUTHENTICATION_FAILED: &str = "阿里云鉴权失败，请检查凭据与权限";
const CANCELLED: &str = "识别已取消";
const TIMEOUT: &str = "阿里云请求超时，请稍后重试";

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliyunConfig {
    pub app_key: String,
    pub access_key_id: String,
    pub access_key_secret: String,
}

impl fmt::Debug for AliyunConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AliyunConfig").finish_non_exhaustive()
    }
}

impl AliyunConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("AppKey", &self.app_key),
            ("AccessKey ID", &self.access_key_id),
            ("AccessKey Secret", &self.access_key_secret),
        ] {
            if value.trim().is_empty() {
                return Err(format!("阿里云配置缺少 {name}"));
            }
            if value.len() > 4096 || value.trim() != value || value.chars().any(char::is_control) {
                return Err(format!("阿里云配置中的 {name} 格式无效"));
            }
        }
        Ok(())
    }
}

pub struct AliyunTranscriber {
    config: AliyunConfig,
    cancel: Arc<AtomicBool>,
    network: Option<Network>,
}

impl AliyunTranscriber {
    pub fn new(config: AliyunConfig) -> Self {
        Self {
            config,
            cancel: Arc::default(),
            network: None,
        }
    }

    pub fn with_cancellation(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn transcribe(&mut self, wav: &[u8]) -> Result<String, String> {
        self.transcribe_at(wav, TOKEN_ENDPOINT, RECOGNITION_ENDPOINT)
    }

    fn transcribe_at(
        &mut self,
        wav: &[u8],
        token_endpoint: &str,
        recognition_endpoint: &str,
    ) -> Result<String, String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        self.config.validate()?;
        // The capture encoder emits a 44-byte header and mono 16 kHz PCM16.
        if wav.len() <= WAV_HEADER_BYTES || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
            return Err("录音 WAV 格式无效".into());
        }
        if wav.len() - WAV_HEADER_BYTES > MAX_PCM_BYTES {
            return Err("阿里云一句话识别最多支持 60 秒".into());
        }
        let Network {
            runtime,
            client,
            token,
        } = match &mut self.network {
            Some(network) => network,
            empty => empty.insert(Network::new()?),
        };
        runtime.block_on(async {
            let cancelled = async {
                while !self.cancel.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            };
            let recognition = recognize(
                client,
                &self.config,
                token,
                wav,
                token_endpoint,
                recognition_endpoint,
            );
            tokio::select! {
                biased;
                _ = cancelled => Err(CANCELLED.into()),
                result = tokio::time::timeout(REQUEST_TIMEOUT, recognition) => {
                    result.map_err(|_| TIMEOUT.to_owned())?
                }
            }
        })
    }
}

struct Network {
    runtime: tokio::runtime::Runtime,
    client: Client,
    token: Option<Token>,
}

impl Network {
    fn new() -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "无法启动阿里云网络请求")?;
        let client = Client::builder()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| "无法创建阿里云 HTTP 客户端")?;
        Ok(Self {
            runtime,
            client,
            token: None,
        })
    }
}

struct Token {
    header: HeaderValue,
    expire_time: i64,
}

impl Token {
    fn is_current(&self) -> bool {
        self.expire_time > chrono::Utc::now().timestamp() + TOKEN_REFRESH_MARGIN_SECS
    }
}

async fn recognize(
    client: &Client,
    config: &AliyunConfig,
    token: &mut Option<Token>,
    wav: &[u8],
    token_endpoint: &str,
    recognition_endpoint: &str,
) -> Result<String, String> {
    let current = match &mut *token {
        Some(current) if current.is_current() => current,
        stale => stale.insert(request_token(client, config, token_endpoint).await?),
    };
    let response = send(
        client
            .post(recognition_endpoint)
            .query(&[
                ("appkey", config.app_key.as_str()),
                ("format", "wav"),
                ("sample_rate", "16000"),
                ("enable_punctuation_prediction", "true"),
            ])
            .header("X-NLS-Token", current.header.clone())
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(wav.to_vec()),
    )
    .await?;
    if matches!(
        response.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        *token = None;
    }
    check_status(response.status())?;

    #[derive(Deserialize)]
    struct RecognitionResponse {
        status: u32,
        result: Option<String>,
    }
    let response: RecognitionResponse = decode(response, "阿里云识别响应格式无效").await?;
    match response.status {
        20_000_000 => response
            .result
            .ok_or_else(|| "阿里云响应缺少识别文本".into()),
        40_000_001 => {
            *token = None;
            Err(AUTHENTICATION_FAILED.into())
        }
        40_000_005 => Err("阿里云请求限流，请稍后重试".into()),
        _ => Err("阿里云识别失败，请检查 AppKey、权限与音频限制".into()),
    }
}

async fn request_token(
    client: &Client,
    config: &AliyunConfig,
    endpoint: &str,
) -> Result<Token, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct TokenPayload {
        id: String,
        expire_time: i64,
    }
    #[derive(Deserialize)]
    struct TokenResponse {
        #[serde(rename = "Token")]
        token: TokenPayload,
    }
    let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let nonce = uuid::Uuid::new_v4().to_string();
    let query = token_query(config, &timestamp, &nonce);
    let response = send(client.get(format!("{endpoint}?{query}"))).await?;
    check_status(response.status())?;
    let TokenResponse {
        token: TokenPayload { id, expire_time },
    } = decode(response, "阿里云 Token 响应格式无效").await?;
    if id.trim().is_empty() {
        return Err("阿里云 Token 响应缺少访问令牌".into());
    }
    let mut header = HeaderValue::from_str(&id).map_err(|_| "阿里云返回的 Token 格式无效")?;
    header.set_sensitive(true);
    let token = Token {
        header,
        expire_time,
    };
    if !token.is_current() {
        return Err("阿里云 Token 即将过期，请检查系统时间".into());
    }
    Ok(token)
}

fn token_query(config: &AliyunConfig, timestamp: &str, nonce: &str) -> String {
    // Aliyun RPC signs the URL-encoded parameters in lexicographic order.
    let canonical = [
        ("AccessKeyId", config.access_key_id.as_str()),
        ("Action", "CreateToken"),
        ("Format", "JSON"),
        ("RegionId", "cn-shanghai"),
        ("SignatureMethod", "HMAC-SHA1"),
        ("SignatureNonce", nonce),
        ("SignatureVersion", "1.0"),
        ("Timestamp", timestamp),
        ("Version", "2019-02-28"),
    ]
    .into_iter()
    .map(|(name, value)| format!("{name}={}", percent_encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    let signed = format!("GET&%2F&{}", percent_encode(&canonical));
    let key = format!("{}&", config.access_key_secret);
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key.as_bytes()).expect("valid HMAC key");
    mac.update(signed.as_bytes());
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    format!("{canonical}&Signature={}", percent_encode(&signature))
}

fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

async fn send(request: RequestBuilder) -> Result<Response, String> {
    request.send().await.map_err(|error| {
        if error.is_timeout() {
            TIMEOUT.into()
        } else {
            "阿里云请求失败，请检查网络与服务连接".into()
        }
    })
}

fn check_status(status: StatusCode) -> Result<(), String> {
    match status {
        status if status.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(AUTHENTICATION_FAILED.into()),
        StatusCode::TOO_MANY_REQUESTS => Err("阿里云请求限流，请稍后重试".into()),
        _ => Err("阿里云请求失败，请检查服务状态".into()),
    }
}

async fn decode<T: serde::de::DeserializeOwned>(
    mut response: Response,
    invalid_json_message: &str,
) -> Result<T, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取阿里云响应失败")? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err("阿里云响应超过大小限制".into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| invalid_json_message.into())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
    };

    use super::*;

    fn config() -> AliyunConfig {
        AliyunConfig {
            app_key: "test-app".into(),
            access_key_id: "my_access_key_id".into(),
            access_key_secret: "my_access_key_secret".into(),
        }
    }

    fn wav() -> Vec<u8> {
        crate::pcm16_wav(16_000, &[1, 2, 3])
    }

    fn read_request(listener: &TcpListener) -> (TcpStream, String, Vec<u8>) {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let body_len = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|n| n.trim().parse().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0; body_len];
        reader.read_exact(&mut body).unwrap();
        (stream, headers, body)
    }

    #[test]
    fn token_query_matches_the_public_signature_vector() {
        let query = token_query(
            &config(),
            "2019-04-18T08:32:31Z",
            "b924c8c3-6d03-4c5d-ad36-d984d3116788",
        );
        assert!(query.ends_with("&Signature=hHq4yNsPitlfDJ2L0nQPdugdEzM%3D"));
        assert!(!query.contains("my_access_key_secret"));
        assert_eq!(percent_encode("a +测*~"), "a%20%2B%E6%B5%8B%2A~");
    }

    #[test]
    fn sends_complete_wav_reuses_token_and_redacts_vendor_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let expiry = chrono::Utc::now().timestamp() + 3600;
            let token = serde_json::json!({"Token": {"Id": "test-token", "ExpireTime": expiry}});
            let token = token.to_string();
            for (status, response) in [
                ("200 OK", token.as_str()),
                ("200 OK", r#"{"status":20000000,"result":"你好\n世界"}"#),
                ("200 OK", r#"{"status":20000000,"result":""}"#),
                ("429 Too Many Requests", "secret-marker"),
                ("200 OK", "invalid-json secret-marker"),
            ] {
                let (mut stream, headers, body) = read_request(&listener);
                if response == token {
                    assert!(headers.starts_with("GET /?AccessKeyId=my_access_key_id&"));
                    assert!(headers.contains("Action=CreateToken&"));
                    assert!(headers.contains("SignatureMethod=HMAC-SHA1&"));
                    assert!(!headers.contains("my_access_key_secret"));
                    assert!(body.is_empty());
                } else {
                    assert!(
                        headers.starts_with("POST /?appkey=test-app&format=wav&sample_rate=16000&")
                    );
                    let headers = headers.to_ascii_lowercase();
                    assert!(headers.contains("\r\nx-nls-token: test-token\r\n"));
                    assert!(headers.contains("\r\ncontent-type: application/octet-stream\r\n"));
                    assert_eq!(body, wav());
                }
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        let mut transcriber = AliyunTranscriber::new(config());
        assert!(transcriber.network.is_none());
        let mut transcribe = || transcriber.transcribe_at(&wav(), &endpoint, &endpoint);
        assert_eq!(transcribe().unwrap(), "你好\n世界");
        assert_eq!(transcribe().unwrap(), "");
        assert_eq!(transcribe().unwrap_err(), "阿里云请求限流，请稍后重试");
        assert_eq!(transcribe().unwrap_err(), "阿里云识别响应格式无效");
        server.join().unwrap();
    }

    #[test]
    fn cancels_inflight_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let cancel = Arc::new(AtomicBool::new(false));
        let (arrived, request) = mpsc::channel();
        let (complete, result) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _, _) = read_request(&listener);
            arrived.send(()).unwrap();
            // Wait for the HTTP client to close the connection without a response.
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let worker_cancel = cancel.clone();
        let worker = thread::spawn(move || {
            let mut transcriber = AliyunTranscriber::new(config()).with_cancellation(worker_cancel);
            complete
                .send(transcriber.transcribe_at(&wav(), &endpoint, &endpoint))
                .unwrap();
        });
        request.recv_timeout(Duration::from_secs(3)).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap_err(),
            CANCELLED
        );
        worker.join().unwrap();
        server.join().unwrap();
    }
}
