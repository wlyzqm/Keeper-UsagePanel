pub mod metrics;
use chrono::{DateTime, Datelike, Days, Duration, NaiveDate, TimeZone, Utc};
use metrics::*;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error as StdError,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use tokio::sync::Mutex;

#[derive(Default, Clone, Deserialize, Serialize)]
pub struct Query {
    #[serde(default = "today")]
    pub range: String,
    #[serde(default)]
    pub api_key_id: String,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub window_role: String,
}
fn today() -> String {
    "today".into()
}
impl Query {
    pub fn params(&self, now: DateTime<Utc>) -> Result<Vec<(String, String)>, String> {
        let mut p = vec![];
        let range = if self.range.is_empty() {
            "today"
        } else {
            &self.range
        };
        match range {
            "today" | "yesterday" | "7d" | "30d" => p.push(("range".into(), range.into())),
            "month" => {
                let date = now.with_timezone(&beijing()).date_naive();
                p.extend([
                    ("range".into(), "custom".into()),
                    ("unit".into(), "day".into()),
                    (
                        "start".into(),
                        format!("{}-{:02}-01", date.year(), date.month()),
                    ),
                    ("end".into(), date.to_string()),
                ]);
            }
            "custom" => {
                let (a, b) = self.dates()?;
                p.extend([
                    ("range".into(), "custom".into()),
                    ("unit".into(), "day".into()),
                    ("start".into(), a.to_string()),
                    ("end".into(), b.to_string()),
                ]);
            }
            _ => return Err("不支持的日期范围".into()),
        }
        if !self.api_key_id.is_empty() {
            p.push(("api_key_id".into(), self.api_key_id.clone()));
        }
        Ok(p)
    }
    fn dates(&self) -> Result<(NaiveDate, NaiveDate), String> {
        let a = NaiveDate::parse_from_str(&self.start, "%Y-%m-%d").map_err(|_| "请选择开始日期")?;
        let b = NaiveDate::parse_from_str(&self.end, "%Y-%m-%d").map_err(|_| "请选择结束日期")?;
        if a > b {
            return Err("开始日期不能晚于结束日期".into());
        }
        Ok((a, b))
    }
    fn bounds(&self, now: DateTime<Utc>) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
        let date = now.with_timezone(&beijing()).date_naive();
        let midnight = |d: NaiveDate| {
            beijing()
                .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                .unwrap()
                .with_timezone(&Utc)
        };
        let start = midnight(date);
        let end = start + Duration::days(1);
        Ok(match self.range.as_str() {
            "7d" => (now - Duration::days(7), now),
            "30d" => (now - Duration::days(30), now),
            "yesterday" => (start - Duration::days(1), start),
            "month" => (midnight(date.with_day(1).unwrap()), end),
            "custom" => {
                let (a, b) = self.dates()?;
                (midnight(a), midnight(b) + Duration::days(1))
            }
            _ => (start, end),
        })
    }
}
pub fn validate_endpoint(endpoint: &str, allow_http: bool) -> Result<Url, String> {
    let mut url = Url::parse(endpoint.trim()).map_err(|_| "请输入完整的 Keeper 地址")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("地址只支持 HTTP / HTTPS".into());
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("地址不能包含账号、查询参数或 # 片段".into());
    }
    if url.scheme() == "http"
        && !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        && !allow_http
    {
        return Err("公网请使用 HTTPS；专网 HTTP 请勾选允许选项".into());
    }
    url.set_path(&format!("{}/", url.path().trim_end_matches('/')));
    Ok(url)
}
pub fn browser_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "控制台地址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("控制台链接仅支持不含登录凭据的 HTTP / HTTPS 地址".into());
    }
    Ok(url)
}
// Same public URL and management.html convention as Keeper's UsagePage.
pub fn cpa_console_url(base: &Url, configured: Option<&str>) -> Result<String, String> {
    let origin = base.origin().ascii_serialization();
    let raw = configured.unwrap_or(&origin).trim();
    if raw.is_empty() {
        return Err("Keeper 未提供 CPA 控制台地址".into());
    }
    let prepared = if raw.starts_with('/') {
        Url::parse(&origin)
            .unwrap()
            .join(raw)
            .map_err(|_| "CPA 地址无效")?
            .to_string()
    } else if raw.contains("://") {
        raw.to_string()
    } else {
        format!("{}://{}", base.scheme(), raw)
    };
    let mut url = browser_url(&prepared)?;
    if !url.path().ends_with("/management.html") {
        url.set_path(&format!(
            "{}/management.html",
            url.path().trim_end_matches('/')
        ));
        url.set_query(None);
        url.set_fragment(None);
    }
    Ok(url.to_string())
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    Admin,
    ApiKey,
}

pub struct Keeper {
    http: Client,
    base: Url,
    route: String,
    verify_tls: bool,
    password: String,
    auth_mode: AuthMode,
    session: Mutex<Value>,
    login_error: Mutex<Option<String>>,
    login_retry: Mutex<Option<Instant>>,
    activity_gate: Mutex<Option<Instant>>,
    overview_gate: Mutex<Option<Instant>>,
    authenticated: AtomicBool,
    login_gate: Mutex<()>,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
    identities: Mutex<HashMap<String, Value>>,
    counter: Mutex<(u64, String, Counter)>,
}

pub fn configured_http_client(
    proxy_url: &str,
    allow_invalid_certificates: bool,
    timeout_seconds: u64,
    redirect_limit: usize,
) -> Result<(Client, String), String> {
    configured_http_client_with_user_agent(
        proxy_url,
        allow_invalid_certificates,
        timeout_seconds,
        redirect_limit,
        None,
    )
}

fn configured_http_client_with_user_agent(
    proxy_url: &str,
    allow_invalid_certificates: bool,
    timeout_seconds: u64,
    redirect_limit: usize,
    user_agent: Option<&str>,
) -> Result<(Client, String), String> {
    let redirect = if redirect_limit == 0 {
        reqwest::redirect::Policy::none()
    } else {
        reqwest::redirect::Policy::limited(redirect_limit)
    };
    let mut builder = Client::builder()
        .no_proxy()
        .cookie_store(true)
        .redirect(redirect)
        .danger_accept_invalid_certs(allow_invalid_certificates)
        .timeout(std::time::Duration::from_secs(timeout_seconds));
    if let Some(user_agent) = user_agent {
        builder = builder.user_agent(user_agent);
    }
    let route = if !proxy_url.trim().is_empty() {
        let proxy = Url::parse(proxy_url.trim())
            .map_err(|_| "代理地址无效，请包含 http:// 或 socks5://")?;
        if !matches!(proxy.scheme(), "http" | "https" | "socks5" | "socks5h")
            || proxy.host_str().is_none()
            || proxy.query().is_some()
            || proxy.fragment().is_some()
            || proxy.path() != "/" && !proxy.path().is_empty()
        {
            return Err("代理仅支持 HTTP / HTTPS / SOCKS5 / SOCKS5H 地址，不含路径或参数".into());
        }
        let route = format!(
            "proxy {}://{}{}",
            proxy.scheme(),
            proxy.host_str().unwrap_or("unknown"),
            proxy
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default()
        );
        builder = builder
            .proxy(reqwest::Proxy::all(proxy).map_err(|_| "无法创建代理，请检查地址与端口")?);
        route
    } else {
        "direct".into()
    };
    Ok((builder.build().map_err(|_| "无法创建连接")?, route))
}

impl Keeper {
    pub fn new(endpoint: &str, password: &str, allow_http: bool) -> Result<Self, String> {
        Self::with_proxy(endpoint, password, allow_http, "")
    }
    pub fn with_proxy(
        endpoint: &str,
        password: &str,
        allow_http: bool,
        proxy_url: &str,
    ) -> Result<Self, String> {
        Self::connect(endpoint, password, allow_http, proxy_url, AuthMode::Admin)
    }
    pub fn connect(
        endpoint: &str,
        password: &str,
        allow_http: bool,
        proxy_url: &str,
        auth_mode: AuthMode,
    ) -> Result<Self, String> {
        Self::connect_with_tls(endpoint, password, allow_http, proxy_url, auth_mode, false)
    }
    pub fn connect_with_tls(
        endpoint: &str,
        password: &str,
        allow_http: bool,
        proxy_url: &str,
        auth_mode: AuthMode,
        allow_invalid_certificates: bool,
    ) -> Result<Self, String> {
        if auth_mode == AuthMode::ApiKey && password.trim().is_empty() {
            return Err("请输入 CPA API Key（sk）".into());
        }
        let base = validate_endpoint(endpoint, allow_http)?;
        let role = if auth_mode == AuthMode::ApiKey {
            "sk"
        } else {
            "admin"
        };
        let user_agent = format!("Keeper-UsagePanel_{} {role}", env!("CARGO_PKG_VERSION"));
        let (http, route) = configured_http_client_with_user_agent(
            proxy_url,
            allow_invalid_certificates,
            25,
            0,
            Some(&user_agent),
        )?;
        Ok(Self {
            http,
            base,
            route,
            verify_tls: !allow_invalid_certificates,
            password: password.into(),
            auth_mode,
            session: Mutex::new(Value::Null),
            login_error: Mutex::new(None),
            login_retry: Mutex::new(None),
            activity_gate: Mutex::new(None),
            overview_gate: Mutex::new(None),
            authenticated: AtomicBool::new(false),
            login_gate: Mutex::new(()),
            cache: Mutex::new(HashMap::new()),
            identities: Mutex::new(HashMap::new()),
            counter: Mutex::new((0, String::new(), Counter::default())),
        })
    }
    fn url(&self, path: &str, params: &[(String, String)]) -> Result<Url, String> {
        let mut url = self
            .base
            .join(&format!("api/v1/{path}"))
            .map_err(|_| "接口地址无效")?;
        if !params.is_empty() {
            url.query_pairs_mut().extend_pairs(params);
        }
        Ok(url)
    }
    fn transport_error(&self, summary: &str, stage: &str, mut error: reqwest::Error) -> String {
        let target = error
            .url()
            .map(|url| {
                format!(
                    "{}://{}{}{}",
                    url.scheme(),
                    url.host_str().unwrap_or("unknown"),
                    url.port()
                        .map(|port| format!(":{port}"))
                        .unwrap_or_default(),
                    url.path()
                )
            })
            .unwrap_or_else(|| {
                format!(
                    "{}://{}{}{}",
                    self.base.scheme(),
                    self.base.host_str().unwrap_or("unknown"),
                    self.base
                        .port()
                        .map(|port| format!(":{port}"))
                        .unwrap_or_default(),
                    self.base.path()
                )
            });
        let classification = format!(
            "timeout={} connect={} request={} status={}",
            error.is_timeout(),
            error.is_connect(),
            error.is_request(),
            error
                .status()
                .map(|status| status.as_u16().to_string())
                .unwrap_or_else(|| "none".into())
        );
        error = error.without_url();
        let mut details = vec![error.to_string()];
        let mut source = error.source();
        while let Some(cause) = source {
            let detail = cause.to_string();
            if details.last() != Some(&detail) {
                details.push(detail);
            }
            source = cause.source();
        }
        let detail = details
            .into_iter()
            .enumerate()
            .map(|(index, value)| format!("cause[{index}]={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{summary}\n\nERRLOG\ntime={}\nstage={stage}\nroute={}\ntarget={target}\ntls_verify={}\n{classification}\n{detail}",
            Utc::now().to_rfc3339(),
            self.route,
            if self.verify_tls { "enabled" } else { "disabled" }
        )
    }
    fn response_error(&self, summary: &str, stage: &str, status: u16) -> String {
        format!(
            "{summary}\n\nERRLOG\ntime={}\nstage={stage}\nroute={}\ntarget={}://{}{}{}\ntls_verify={}\nhttp_status={status}",
            Utc::now().to_rfc3339(),
            self.route,
            self.base.scheme(),
            self.base.host_str().unwrap_or("unknown"),
            self.base
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default(),
            self.base.path(),
            if self.verify_tls { "enabled" } else { "disabled" }
        )
    }
    pub async fn login(&self) -> Result<(), String> {
        let _gate = self.login_gate.lock().await;
        if self.authenticated.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(error) = &*self.login_error.lock().await {
            return Err(error.clone());
        }
        if self
            .login_retry
            .lock()
            .await
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Err("Keeper 登录限流，等待一分钟后重试".into());
        }
        let (path, body) = if self.is_viewer() {
            ("auth/api-key-login", json!({"apiKey":self.password}))
        } else {
            ("auth/login", json!({"password":self.password}))
        };
        let response = self
            .http
            .post(self.url(path, &[])?)
            .header("X-CPA-Usage-Keeper-Request", "fetch")
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                self.transport_error(
                    "无法连接 Keeper，请检查地址、代理与网络",
                    "login.request",
                    error,
                )
            })?;
        match response.status().as_u16() {
            200 | 204 => {}
            401 | 403 => {
                let error = "登录凭据无效或 Key 已停用，请在连接设置中重新填写".to_string();
                *self.login_error.lock().await = Some(error.clone());
                return Err(error);
            }
            429 => {
                *self.login_retry.lock().await =
                    Some(Instant::now() + std::time::Duration::from_secs(60));
                return Err("Keeper 登录过于频繁，请一分钟后重新连接".into());
            }
            status => {
                return Err(self.response_error(
                    "Keeper 登录失败，请检查地址是否包含 /usage",
                    "login.response",
                    status,
                ))
            }
        }
        let response = self
            .http
            .get(self.url("auth/session", &[])?)
            .send()
            .await
            .map_err(|error| {
                self.transport_error("无法确认 Keeper 登录权限", "session.request", error)
            })?;
        if !response.status().is_success() {
            return Err(self.response_error(
                "无法确认 Keeper 登录权限",
                "session.response",
                response.status().as_u16(),
            ));
        }
        let session: Value = response.json().await.map_err(|_| "Keeper 会话信息无效")?;
        let expected = if self.is_viewer() {
            "api_key_viewer"
        } else {
            "admin"
        };
        if session["authenticated"] != true || s(&session, "role") != expected {
            let error = "Keeper 返回的角色与登录方式不符；sk 登录需要开启 Keeper 认证".to_string();
            *self.login_error.lock().await = Some(error.clone());
            return Err(error);
        }
        *self.session.lock().await = json!({"role":expected,"api_key":{
            "alias":s(&session["api_key"],"alias"),
            "display_key":s(&session["api_key"],"display_key")
        }});
        self.authenticated.store(true, Ordering::SeqCst);
        Ok(())
    }
    pub fn is_viewer(&self) -> bool {
        self.auth_mode == AuthMode::ApiKey
    }
    pub async fn access(&self) -> Result<Value, String> {
        self.login().await?;
        Ok(self.session.lock().await.clone())
    }
    pub async fn console_url(&self) -> Result<String, String> {
        if self.is_viewer() {
            return Err("Keeper 仅向管理员提供 CPA 控制台地址".into());
        }
        let status = self.cached("status", &[], 60).await?;
        cpa_console_url(&self.base, status["cpa_public_url"].as_str())
    }
    pub async fn logout(&self) -> Result<(), String> {
        self.request("auth/logout", &[], Some(json!({}))).await?;
        self.authenticated.store(false, Ordering::SeqCst);
        Ok(())
    }
    async fn request(
        &self,
        path: &str,
        params: &[(String, String)],
        body: Option<Value>,
    ) -> Result<Value, String> {
        // Enforce the role in Rust as well as the UI, including direct IPC calls.
        if self.is_viewer() && !matches!(path, "key-overview" | "key-activity" | "auth/logout") {
            return Err("sk 登录无权访问此指标".into());
        }
        // Keeper limits each viewer overview/activity route to one request per second,
        // shared by widget polling, scoped health and the detail window.
        let mut rate_guard = if self.is_viewer() && path == "key-activity" {
            Some(self.activity_gate.lock().await)
        } else if self.is_viewer() && path == "key-overview" {
            Some(self.overview_gate.lock().await)
        } else {
            None
        };
        for attempt in 0..2 {
            self.login().await?;
            if let Some(guard) = rate_guard.as_mut() {
                if let Some(last) = **guard {
                    let delay =
                        std::time::Duration::from_millis(1100).saturating_sub(last.elapsed());
                    tokio::time::sleep(delay).await;
                }
                // Record before send as well so cancellation still leaves a rate-limit baseline.
                **guard = Some(Instant::now());
            }
            let url = self.url(path, params)?;
            let request = if let Some(ref b) = body {
                self.http
                    .post(url)
                    .header("X-CPA-Usage-Keeper-Request", "fetch")
                    .json(b)
            } else {
                self.http.get(url)
            };
            let response = request.send().await.map_err(|error| {
                self.transport_error(
                    "连接超时或网络不可达，请检查 Keeper 地址与代理",
                    &format!("api.{path}"),
                    error,
                )
            })?;
            if let Some(guard) = rate_guard.as_mut() {
                **guard = Some(Instant::now());
            }
            if response.status().as_u16() == 401 {
                self.authenticated.store(false, Ordering::SeqCst);
                if attempt == 0 {
                    continue;
                }
                return Err("Keeper 会话失效，请重新登录".into());
            }
            if !response.status().is_success() {
                return Err(match response.status().as_u16() {
                    404 => "接口不存在，请检查 /usage 路径与 Keeper 版本",
                    400 => "Keeper 不支持此日期范围或账户类型",
                    403 => "当前登录身份无权访问此指标，请重新连接",
                    429 => "Keeper 请求限流，请稍后重试",
                    _ => "Keeper 暂不可用，请稍后重试",
                }
                .into());
            }
            if response.status().as_u16() == 204 {
                return Ok(json!({}));
            }
            return response
                .json()
                .await
                .map_err(|_| "Keeper 未返回 JSON，请检查地址是否正确".into());
        }
        unreachable!()
    }
    async fn cached(
        &self,
        path: &str,
        params: &[(String, String)],
        ttl: u64,
    ) -> Result<Value, String> {
        let key = self.url(path, params)?.to_string();
        if let Some((at, v)) = self.cache.lock().await.get(&key) {
            if at.elapsed().as_secs() < ttl {
                return Ok(v.clone());
            }
        }
        let value = self.request(path, params, None).await?;
        let mut cache = self.cache.lock().await;
        if cache.len() > 32 {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), value.clone()));
        Ok(value)
    }
    async fn cached_post(&self, path: &str, body: Value, ttl: u64) -> Result<Value, String> {
        let key = format!("POST {} {}", self.url(path, &[])?, body);
        if let Some((at, value)) = self.cache.lock().await.get(&key) {
            if at.elapsed().as_secs() < ttl {
                return Ok(value.clone());
            }
        }
        let value = self.request(path, &[], Some(body)).await?;
        let mut cache = self.cache.lock().await;
        if cache.len() > 32 {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), value.clone()));
        Ok(value)
    }
    pub async fn sample(&self) -> Result<Value, String> {
        self.sample_scoped("", 0).await
    }
    pub async fn sample_scoped(&self, api_key_id: &str, revision: u64) -> Result<Value, String> {
        if self.is_viewer() && !api_key_id.is_empty() {
            return Err("sk 登录只能查看自身用量".into());
        }
        let mut scoped = self.counter.lock().await;
        if scoped.0 != revision || scoped.1 != api_key_id {
            *scoped = (revision, api_key_id.into(), Counter::default());
        }
        let counter = &mut scoped.2;
        let activity_path = if self.is_viewer() {
            "key-activity"
        } else {
            "usage/activity"
        };
        let mut params = vec![("window".into(), "today".into())];
        if !api_key_id.is_empty() {
            params.push(("api_key_id".into(), api_key_id.into()));
        }
        let today = self.request(activity_path, &params, None).await?;
        if s(&today, "timezone") != "Asia/Shanghai" {
            return Err("Keeper 时区需设为 Asia/Shanghai，才能按北京时间统计今日用量".into());
        }
        let date = DateTime::parse_from_rfc3339(s(&today, "window_start"))
            .map_err(|_| "Keeper 今日时间字段异常")?
            .with_timezone(&beijing())
            .date_naive();
        if !today["input_tokens"].is_i64()
            || !today["output_tokens"].is_i64()
            || !today["total_tokens"].is_i64()
        {
            return Err("今日累计字段缺失，保留上次采样基线".into());
        }
        let at = Utc::now();
        let reading = Reading {
            day: date,
            input: n(&today, "input_tokens"),
            output: n(&today, "output_tokens"),
            at,
        };
        let mut closed = None;
        if let Some(previous) = &counter.previous {
            if date > previous.day && (date - previous.day).num_days() <= 364 {
                let q = Query {
                    range: "custom".into(),
                    api_key_id: api_key_id.into(),
                    start: previous.day.to_string(),
                    end: date.checked_sub_days(Days::new(1)).unwrap().to_string(),
                    ..Default::default()
                };
                closed = Some(if self.is_viewer() {
                    let data = self.request("key-activity", &q.params(at)?, None).await?;
                    Totals {
                        input_tokens: n(&data, "input_tokens"),
                        output_tokens: n(&data, "output_tokens"),
                        ..Default::default()
                    }
                } else {
                    totals(&self.request("usage/analysis", &q.params(at)?, None).await?)
                });
            }
        }
        let (mut success, mut failure, mut page, mut pages) = (0, 0, 1, 1);
        let scoped_health = self.is_viewer() || !api_key_id.is_empty();
        if scoped_health {
            let mut p = vec![("range".into(), "5h".into())];
            if !api_key_id.is_empty() {
                p.push(("api_key_id".into(), api_key_id.into()));
            }
            let data = self.cached(activity_path, &p, 15).await?;
            (success, failure) = activity_health(&data, Duration::hours(5))?;
        }
        while !scoped_health && page <= pages {
            let data = self
                .cached(
                    "usage/identities/page",
                    &[
                        ("page_size".into(), "100".into()),
                        ("page".into(), page.to_string()),
                        ("active_only".into(), "false".into()),
                    ],
                    10,
                )
                .await?;
            pages = n(&data, "total_pages").max(1);
            for account in rows(&data, "identities") {
                success += n(&account["credential_health"], "total_success");
                failure += n(&account["credential_health"], "total_failure");
            }
            page += 1;
        }
        let delta = counter.accept(reading, closed);
        Ok(
            json!({"sampled_at":at,"timezone":"Asia/Shanghai","today_tokens":n(&today,"total_tokens"),"delta":delta,"health":{"label":health(success,failure),"success":success,"failure":failure,"basis":if scoped_health {"key_requests"} else {"credentials"}}}),
        )
    }
    pub async fn view(&self, view: &str, q: Query) -> Result<Value, String> {
        let now = Utc::now();
        let params = q.params(now)?;
        if !q.api_key_id.is_empty()
            && matches!(view, "accounts" | "quota" | "quota-history" | "errors")
        {
            return Err("认证账户指标不支持按 Key owner 归属；请切回全部 Key".into());
        }
        if self.is_viewer() {
            if view != "summary" || !q.api_key_id.is_empty() {
                return Err("sk 登录只开放自身用量总览，不开放管理指标".into());
            }
            let overview = self.cached("key-overview", &params, 8).await?;
            let activity_params = if q.range.is_empty() || q.range == "today" {
                vec![("window".into(), "today".into())]
            } else {
                params
            };
            let activity = self.cached("key-activity", &activity_params, 8).await?;
            return Ok(json!({"overview":overview,"activity":activity}));
        }
        match view {
            "keys" => return self.cached("usage/api-keys/options", &[], 60).await,
            "summary" => {
                let overview = self.cached("usage/overview", &params, 8).await?;
                let analysis = self.cached("usage/analysis", &params, 15).await?;
                let models = rows(&analysis, "model_efficiency")
                    .filter(|model| n(model, "requests") > 0 || n(model, "total_tokens") > 0)
                    .collect::<Vec<_>>();
                let unpriced_models = models
                    .iter()
                    .filter(|model| model["cost_available"] != true)
                    .map(|model| s(model, "model"))
                    .filter(|model| !model.is_empty())
                    .collect::<Vec<_>>();
                let cost_summary = analysis
                    .get("cost_summary")
                    .filter(|summary| summary.is_object())
                    .unwrap_or(&analysis["cost_breakdown"]);
                let cost_coverage = json!({
                    "total_models": models.len(),
                    "priced_models": models.len().saturating_sub(unpriced_models.len()),
                    "unpriced_models": unpriced_models,
                    "complete": cost_summary["cost_available"] == true,
                });
                return Ok(
                    json!({"overview":overview,"activity":totals(&analysis),"cost_coverage":cost_coverage}),
                );
            }
            "analysis" => return self.cached("usage/analysis", &params, 15).await,
            "latency" => return self.cached("usage/analysis/latency", &params, 30).await,
            "accounts" => {
                let mut page = 1;
                let mut total_pages = 1;
                let mut total_count = 0;
                let mut accounts = vec![];
                while page <= total_pages {
                    let data = self
                        .cached(
                            "usage/identities/page",
                            &[
                                ("auth_type".into(), "1".into()),
                                ("page_size".into(), "100".into()),
                                ("page".into(), page.to_string()),
                            ],
                            15,
                        )
                        .await?;
                    total_pages = n(&data, "total_pages").max(1);
                    total_count = n(&data, "total_count").max(total_count);
                    accounts.extend(rows(&data, "identities").cloned());
                    page += 1;
                }
                let auth_indexes = accounts
                    .iter()
                    .map(|account| s(account, "identity").trim())
                    .filter(|identity| !identity.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                let mut identities = self.identities.lock().await;
                for a in &accounts {
                    identities.insert(
                        a["id"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| a["id"].to_string()),
                        a.clone(),
                    );
                }
                drop(identities);
                let quota_items = if auth_indexes.is_empty() {
                    json!([])
                } else {
                    self.cached_post("quota/cache", json!({"auth_indexes":auth_indexes}), 30)
                        .await?["items"]
                        .clone()
                };
                return Ok(json!({
                    "identities": accounts,
                    "total_count": total_count.max(auth_indexes.len() as i64),
                    "quota_items": quota_items
                }));
            }
            _ => {}
        }
        if !q.api_key_id.is_empty() && matches!(view, "quota" | "quota-history" | "errors") {
            return Err("此指标属于认证账户，不支持 Key owner 筛选；请切回全部 Key".into());
        }
        let identity = self
            .identities
            .lock()
            .await
            .get(&q.account_id)
            .cloned()
            .ok_or("请重新选择认证账户")?;
        let auth = s(&identity, "identity");
        let escape = |value: &str| {
            let mut u = Url::parse("https://placeholder.invalid/").unwrap();
            u.path_segments_mut().unwrap().push(value);
            u.path().trim_start_matches('/').to_string()
        };
        match view {
            "quota" => {
                self.request("quota/cache", &[], Some(json!({"auth_indexes":[auth]})))
                    .await
            }
            "quota-history" => {
                if !s(&identity, "type").eq_ignore_ascii_case("codex") {
                    return Ok(json!({"supported":false,"cycles":[]}));
                }
                let role = if q.window_role == "secondary" {
                    "secondary"
                } else {
                    "primary"
                };
                self.cached(
                    &format!("quota/history/{}", escape(auth)),
                    &[("window_role".into(), role.into())],
                    30,
                )
                .await
            }
            "requests" => {
                let mut p = params;
                p.extend([
                    ("auth_type".into(), "1".into()),
                    ("source".into(), auth.into()),
                    ("page_size".into(), "50".into()),
                    ("cursor_mode".into(), "true".into()),
                ]);
                if !q.cursor.is_empty() {
                    p.push(("cursor".into(), q.cursor))
                }
                self.request("usage/events", &p, None).await
            }
            "errors" => {
                let mut p = vec![("page_size".into(), "50".into())];
                if !q.cursor.is_empty() {
                    p.push(("cursor".into(), q.cursor.clone()))
                }
                let data = self
                    .request(
                        &format!("usage/identities/{}/errors", escape(&q.account_id)),
                        &p,
                        None,
                    )
                    .await?;
                filter_errors(data, &q, now)
            }
            _ => Err("未知视图".into()),
        }
    }
}
pub fn filter_errors(data: Value, q: &Query, now: DateTime<Utc>) -> Result<Value, String> {
    let (from, to) = q.bounds(now)?;
    let mut events = vec![];
    let mut oldest = None;
    for event in rows(&data, "events") {
        if let Ok(t) = DateTime::parse_from_rfc3339(s(event, "timestamp")) {
            let t = t.with_timezone(&Utc);
            oldest = Some(oldest.map_or(t, |o: DateTime<Utc>| o.min(t)));
            if t >= from && t < to {
                events.push(event.clone())
            }
        }
    }
    Ok(
        json!({"total_count":events.len(),"events":events,"has_more":data["has_more"]==true&&oldest.is_none_or(|o|o>=from),"next_cursor":data["next_cursor"],"scope_notice":"仅统计本页日期范围内的事件，不代表范围总数；错误不支持按 Key 归属。"}),
    )
}
