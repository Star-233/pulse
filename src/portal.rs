use std::sync::Arc;
use std::time::Duration;

use crate::config::Config;

// 校园网协议层（基于实际抓包与 portal JS 逻辑）
const REDIRECT_URL: &str = "http://www.msftconnecttest.com/redirect";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    AlreadyOnline(String),
    LoggedIn,
}

pub struct PortalClient {
    agent: ureq::Agent,
    pageid: String,
    active_user_id: Option<String>,
    logged_first_hb: bool,
}

impl PortalClient {
    pub fn new(timeout_secs: u64) -> Result<Self, String> {
        let timeout = Duration::from_secs(timeout_secs.max(3));
        let tls = native_tls::TlsConnector::new()
            .map_err(|e| format!("初始化系统 TLS 失败：{}", e))?;
        let agent = ureq::AgentBuilder::new()
            .tls_connector(Arc::new(tls))
            .timeout_connect(timeout)
            .timeout_read(timeout)
            .timeout_write(timeout)
            .build();
        Ok(Self {
            agent,
            pageid: "1".into(),
            active_user_id: None,
            logged_first_hb: false,
        })
    }

    fn base_url(cfg: &Config) -> &str {
        cfg.network.base_url.trim_end_matches('/')
    }

    fn auth_url(cfg: &Config, wlanuserip: &str) -> String {
        format!(
            "{base}/webauth.do?wlanacip={acip}&wlanacname={acname}&wlanuserip={userip}&mac={mac}&vlan={vlan}&url={url}",
            base = Self::base_url(cfg),
            acip = cfg.network.wlanacip.trim(),
            acname = cfg.network.wlanacname.trim(),
            userip = wlanuserip,
            mac = cfg.network.mac.trim(),
            vlan = cfg.network.vlan.trim(),
            url = REDIRECT_URL,
        )
    }

    pub fn login(&mut self, cfg: &Config, wlanuserip: &str) -> Result<LoginOutcome, String> {
        let login_url = Self::auth_url(cfg, wlanuserip);
        let ua = cfg.runtime.user_agent.trim();

        let get_resp = self
            .agent
            .get(&login_url)
            .set("User-Agent", ua)
            .set(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .call()
            .map_err(|e| format!("请求认证页失败：{}", format_ureq_err(e)))?;

        let get_body = get_resp
            .into_string()
            .map_err(|e| format!("读取认证页失败：{}", e))?;

        if let Some(pid) = extract_input_value_by_id(&get_body, "pageid")
            && !pid.is_empty()
        {
            self.pageid = pid;
        }

        // 精确判断登录状态：不能用 body.contains("LOGINSUCC")，因为页面 JS 脚本里恒含该字面量
        if is_logged_in_html(&get_body) {
            let online_uid = extract_online_user_id(&get_body)
                .unwrap_or_else(|| cfg.credentials.user_id.trim().to_string());
            self.active_user_id = Some(online_uid.clone());
            self.logged_first_hb = false;
            return Ok(LoginOutcome::AlreadyOnline(online_uid));
        }

        // 动态提取 <form id="goLoginForm"> 中的有效隐藏字段（避免 serverIp/hostIp 端口变动导致写死失败）
        let mut params = extract_form_inputs(&get_body);
        if params.is_empty() {
            params = default_form_params();
        }

        upsert_param(&mut params, "userId", cfg.credentials.user_id.trim());
        upsert_param(&mut params, "passwd", &cfg.credentials.password);
        upsert_param(&mut params, "remInfo", "on");
        upsert_param(&mut params, "desc_lb", "on");

        let param_refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let resp = self
            .agent
            .post(&login_url)
            .set("Origin", Self::base_url(cfg))
            .set("Referer", &login_url)
            .set("User-Agent", ua)
            .set(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .send_form(&param_refs)
            .map_err(|e| format!("提交认证失败：{}", format_ureq_err(e)))?;

        let body = resp
            .into_string()
            .map_err(|e| format!("读取认证响应失败：{}", e))?;

        if let Some(pid) = extract_input_value_by_id(&body, "pageid")
            && !pid.is_empty()
        {
            self.pageid = pid;
        }

        if is_logged_in_html(&body) {
            let online_uid = extract_online_user_id(&body)
                .unwrap_or_else(|| cfg.credentials.user_id.trim().to_string());
            self.active_user_id = Some(online_uid);
            self.logged_first_hb = false;
            return Ok(LoginOutcome::LoggedIn);
        }

        if let Some(err_msg) = extract_error_message(&body) {
            return Err(err_msg);
        }

        let snippet = truncate_one_line(&body, 160);
        Err(format!("认证页未返回成功标识（片段：{}）", snippet))
    }

    pub fn heartbeat(&mut self, cfg: &Config, wlanuserip: &str) -> Result<(), String> {
        let base = Self::base_url(cfg);
        let url = format!("{}/httpservice/updateSession.do", base);
        let referer = Self::auth_url(cfg, wlanuserip);

        let hb_user_id = self
            .active_user_id
            .as_deref()
            .unwrap_or_else(|| cfg.credentials.user_id.trim());

        let resp = self
            .agent
            .post(&url)
            .set("Accept", "application/json, text/javascript, */*; q=0.01")
            .set("X-Requested-With", "XMLHttpRequest")
            .set("Origin", base)
            .set("Referer", &referer)
            .set("User-Agent", cfg.runtime.user_agent.trim())
            .send_form(&[
                ("pageid", self.pageid.as_str()),
                ("userId", hb_user_id),
                ("wlanuserip", wlanuserip),
            ])
            .map_err(|e| format!("心跳请求异常：{}", format_ureq_err(e)))?;

        let status = resp.status();
        let body = resp.into_string().unwrap_or_default();

        if !self.logged_first_hb {
            self.logged_first_hb = true;
            crate::logger::info(format!(
                "首次心跳响应 HTTP {}：{}",
                status,
                truncate_one_line(&body, 200)
            ));
        }

        if status != 200 {
            return Err(format!("心跳 HTTP {}", status));
        }

        if !is_heartbeat_ok(&body) {
            return Err(format!("心跳返回异常：{}", truncate_one_line(&body, 160)));
        }

        Ok(())
    }
}

fn default_form_params() -> Vec<(String, String)> {
    [
        ("scheme", "https"),
        ("serverIp", "tomcat_server1:443"),
        ("hostIp", "http://127.0.0.1:8444/"),
        ("loginType", ""),
        ("auth_type", "0"),
        ("isBindMac1", "0"),
        ("pageid", "1"),
        ("templatetype", "1"),
        ("listbindmac", "0"),
        ("recordmac", "0"),
        ("isRemind", "1"),
        ("loginTimes", ""),
        ("groupId", ""),
        ("distoken", ""),
        ("echostr", ""),
        ("url", REDIRECT_URL),
        ("isautoauth", ""),
        ("mobile", ""),
        ("notice_pic_loop1", "/portal/uploads/pc/demo3/images/logo.jpg"),
        ("notice_pic_loop2", "/portal/uploads/pc/demo3/images/rrs_bg.jpg"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn upsert_param(params: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some((_, v)) = params.iter_mut().find(|(k, _)| k == key) {
        *v = value.to_string();
    } else {
        params.push((key.to_string(), value.to_string()));
    }
}

/// 精确判定认证页是否已登录：
/// 1. 存在 `<input id="act" ... value="LOGINSUCC" ...>`
/// 2. 或存在 `<input ... id="auth_success" ... value="auth_success" ...>`
pub(crate) fn is_logged_in_html(html: &str) -> bool {
    if let Some(act) = extract_input_value_by_id(html, "act")
        && act.eq_ignore_ascii_case("LOGINSUCC")
    {
        return true;
    }
    if let Some(auth_ok) = extract_input_value_by_id(html, "auth_success")
        && auth_ok.eq_ignore_ascii_case("auth_success")
    {
        return true;
    }
    false
}

/// 从已登录页面提取当前在线账号（用于复用已登录会话保活，避免顶号重登）
pub(crate) fn extract_online_user_id(html: &str) -> Option<String> {
    for id in ["connUserId", "userId", "wispr_userId"] {
        if let Some(val) = extract_input_value_by_id(html, id) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 校验心跳响应 JSON：真实成功响应形如 `{"errcode":"0","errmsg":"操作成功","success":true}`
pub(crate) fn is_heartbeat_ok(body: &str) -> bool {
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("\"success\":false") {
        return false;
    }
    compact.contains("\"success\":true") || compact.contains("\"errcode\":\"0\"")
}

/// 提取登录错误提示（`<input id="errMessage">` 或 `<form id="command">` 中提示）
pub(crate) fn extract_error_message(html: &str) -> Option<String> {
    if let Some(msg) = extract_input_value_by_id(html, "errMessage") {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(cmd_pos) = html.find("id=\"command\"") {
        let tail = &html[cmd_pos..html.len().min(cmd_pos + 2000)];
        if let Some(span_start) = tail.find("<span")
            && let Some(gt_rel) = tail[span_start..].find('>')
            && let Some(end_rel) = tail[span_start + gt_rel + 1..].find("</span>")
        {
            let text = tail[span_start + gt_rel + 1..span_start + gt_rel + 1 + end_rel].trim();
            if !text.is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// 解析 `<form id="goLoginForm">` 内所有未 disabled 的 `<input type="hidden" name="...">`
pub(crate) fn extract_form_inputs(html: &str) -> Vec<(String, String)> {
    let lower = html.to_ascii_lowercase();
    let Some(form_pos) = lower.find("id=\"gologinform\"") else {
        return Vec::new();
    };
    let form_tail = &html[form_pos..];
    let form_end = form_tail
        .to_ascii_lowercase()
        .find("</form>")
        .unwrap_or(form_tail.len());
    let form_html = &form_tail[..form_end];

    let mut result = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = form_html[cursor..].to_ascii_lowercase().find("<input") {
        let start = cursor + rel;
        let Some(gt_rel) = form_html[start..].find('>') else {
            break;
        };
        let tag = &form_html[start..start + gt_rel + 1];
        cursor = start + gt_rel + 1;

        if get_attr(tag, "disabled").is_some() {
            continue;
        }
        let Some(name) = get_attr(tag, "name") else {
            continue;
        };
        if name.is_empty() || name == "userId" || name == "passwd" || name == "other1" || name == "loginType" && result.iter().any(|(k, _): &(String, String)| k == "loginType") {
            continue;
        }
        let ty = get_attr(tag, "type").unwrap_or_default().to_ascii_lowercase();
        if ty != "hidden" {
            continue;
        }
        let value = html_unescape_basic(&get_attr(tag, "value").unwrap_or_default());
        upsert_param(&mut result, &name, &value);
    }
    result
}

pub(crate) fn extract_input_value_by_id(html: &str, target_id: &str) -> Option<String> {
    let target_lower = target_id.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].to_ascii_lowercase().find("<input") {
        let start = cursor + rel;
        let gt_rel = html[start..].find('>')?;
        let tag = &html[start..start + gt_rel + 1];
        cursor = start + gt_rel + 1;

        if let Some(id) = get_attr(tag, "id")
            && id.to_ascii_lowercase() == target_lower
        {
            return Some(html_unescape_basic(&get_attr(tag, "value").unwrap_or_default()));
        }
    }
    None
}

fn get_attr(tag: &str, attr_name: &str) -> Option<String> {
    let target = attr_name.to_ascii_lowercase();
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // 跳过空白
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' {
            break;
        }
        if bytes[i] == b'<' {
            // 跳过标签名
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            continue;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        if name.is_empty() {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &tag[vstart..i];
                if i < bytes.len() {
                    i += 1;
                }
                val.to_string()
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                tag[vstart..i].to_string()
            }
        } else {
            String::new()
        };

        if name.to_ascii_lowercase() == target {
            return Some(value);
        }
    }
    None
}

fn html_unescape_basic(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn format_ureq_err(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, resp) => format!("HTTP {} {}", code, resp.status_text()),
        ureq::Error::Transport(t) => t.to_string(),
    }
}

fn truncate_one_line(s: &str, max_chars: usize) -> String {
    let cleaned: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in cleaned.chars().enumerate() {
        if i >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_literal_loginsucc_is_not_false_positive() {
        let html = r##"
            <form id="goLoginForm" method="post">
              <input id="act" type="hidden" value="" disabled="disabled"/>
              <input id="errMessage" type="hidden" value="账号或密码错误"/>
              <input id="hostIp" name="hostIp" type="hidden" value="http://127.0.0.1:8444/" />
              <input id="wlanuserip" name="wlanuserip" type="hidden" value="10.1.163.12" disabled="disabled"/>
            </form>
            <script>if($("#act").val()=='LOGINSUCC'){console.log('ok');}</script>
        "##;
        assert!(!is_logged_in_html(html));
        assert_eq!(extract_error_message(html).as_deref(), Some("账号或密码错误"));
        let inputs = extract_form_inputs(html);
        assert_eq!(
            inputs,
            vec![("hostIp".to_string(), "http://127.0.0.1:8444/".to_string())]
        );
    }

    #[test]
    fn real_logged_in_input_detected() {
        let html = r#"
            <form id="goLoginForm" method="post">
              <input id="act" type="hidden" value="LOGINSUCC" disabled="disabled"/>
              <input type="hidden" value="auth_success" id="auth_success" />
            </form>
        "#;
        assert!(is_logged_in_html(html));
    }

    #[test]
    fn heartbeat_json_validation() {
        assert!(is_heartbeat_ok(
            r#"{"errcode":"0","errmsg":"操作成功","success":true}"#
        ));
        assert!(is_heartbeat_ok(r#"{ "errcode" : "0" , "success" : true }"#));
        assert!(!is_heartbeat_ok(
            r#"{"errcode":"0","errmsg":"操作失败","success":false}"#
        ));
        assert!(!is_heartbeat_ok(
            r#"{"errcode":"1","errmsg":"会话已过期","success":false}"#
        ));
        assert!(!is_heartbeat_ok("<html><script>location='/webauth.do'</script></html>"));
    }

    #[test]
    fn parse_real_captured_html_if_present() {
        let Ok(path) = std::env::var("PULSE_TEST_HTML") else {
            return;
        };
        let Ok(html) = std::fs::read_to_string(&path) else {
            return;
        };
        assert!(is_logged_in_html(&html));
        assert!(extract_online_user_id(&html).is_some());
        let inputs = extract_form_inputs(&html);
        assert!(inputs.iter().any(|(k, v)| k == "hostIp" && v == "http://127.0.0.1:8444/"));
        assert!(inputs.iter().any(|(k, v)| k == "serverIp" && v == "tomcat_server1:443"));
        assert!(inputs.iter().any(|(k, v)| k == "pageid" && v == "1"));
        assert!(!inputs.iter().any(|(k, _)| k == "wlanuserip"));
        assert!(!inputs.iter().any(|(k, _)| k == "userId"));
        assert!(!inputs.iter().any(|(k, _)| k == "passwd"));
    }
}
