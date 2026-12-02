//! Document-start website password autofill + submission capture bridge for `WebView2`.

/// Incoming message parsed from the injected `http:`/`https:` page autofill script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutofillMessage {
    /// Page detected a login/password field and asks for matching account labels.
    Query,
    /// User (or single-match auto-fill) requested full credentials for a specific saved ID.
    FillRequest { credential_id: i64 },
    /// User submitted a form containing a non-empty password.
    Submit { username: String, password: String },
}

/// Parses a JSON message posted by `AUTOFILL_AND_CAPTURE_SCRIPT`.
///
/// Requires the `"__petal_pw__":1` envelope marker so arbitrary site `postMessage`
/// payloads are ignored.
pub(crate) fn parse_autofill_message(raw_json: &str) -> Option<AutofillMessage> {
    let trimmed = raw_json.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    if extract_json_i64(trimmed, "__petal_pw__") != Some(1) {
        return None;
    }
    let kind = extract_json_string(trimmed, "kind")?;
    match kind.as_str() {
        "query" => Some(AutofillMessage::Query),
        "fill" => {
            let credential_id = extract_json_i64(trimmed, "id")?;
            Some(AutofillMessage::FillRequest { credential_id })
        }
        "submit" => {
            let username = extract_json_string(trimmed, "username").unwrap_or_default();
            let password = extract_json_string(trimmed, "password")?;
            if password.is_empty() {
                return None;
            }
            Some(AutofillMessage::Submit { username, password })
        }
        _ => None,
    }
}

fn find_json_field_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut offset = 0;
    while let Some(pos) = json[offset..].find(&needle) {
        let after_key = offset + pos + needle.len();
        let rest = json[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            return Some(after_colon.trim_start());
        }
        offset = after_key;
    }
    None
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let rest = find_json_field_value(json, key)?;
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let esc = chars.next()?;
            match esc {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\u{08}'),
                'f' => out.push('\u{0C}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(code)
                    {
                        out.push(decoded);
                    }
                }
                other => out.push(other),
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_i64(json: &str, key: &str) -> Option<i64> {
    let rest = find_json_field_value(json, key)?;
    let mut chars = rest.chars().peekable();
    let mut token = String::new();
    if matches!(chars.peek(), Some('-'))
        && let Some(sign) = chars.next()
    {
        token.push(sign);
    }
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() {
            token.push(ch);
            chars.next();
        } else {
            break;
        }
    }
    if token.is_empty() || token == "-" {
        return None;
    }
    token.parse().ok()
}

/// Document-start script injected into `WebView2` tabs for offline password autofill & capture.
///
/// Strictly guards on `window === window.top` and `http:`/`https:` so internal `about:blank`
/// surfaces (`petal://import`) and cross-origin iframes are untouched.
pub(crate) const AUTOFILL_AND_CAPTURE_SCRIPT: &str = r#"(() => {
  if (window !== window.top) return;
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
  const wv = window.chrome && window.chrome.webview;
  if (!wv || typeof wv.postMessage !== 'function') return;
  const post = wv.postMessage.bind(wv);
  const valueDesc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
  const nativeSet = valueDesc && valueDesc.set;

  let matches = [];
  let queried = false;
  let autoFilledOnce = false;
  let activeInput = null;
  let lastSubmitKey = '';
  let lastSubmitAt = 0;
  let dropdownHost = null;
  let dropdownRoot = null;
  let dropdownList = null;

  function setNativeValue(el, val) {
    if (!el) return;
    if (nativeSet) nativeSet.call(el, val);
    else el.value = val;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  }

  function isVisible(el) {
    if (!el || el.disabled || el.readOnly) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }

  function isUserInputCandidate(el) {
    if (!(el instanceof HTMLInputElement)) return false;
    const t = (el.type || 'text').toLowerCase();
    if (t !== 'text' && t !== 'email' && t !== 'tel') return false;
    if (el.autocomplete === 'one-time-code') return false;
    return isVisible(el);
  }

  function findPasswordInputs() {
    return Array.from(document.querySelectorAll('input[type="password"]')).filter(isVisible);
  }

  function findUsernameForPassword(pwEl) {
    const scope = (pwEl && pwEl.form) || (pwEl && pwEl.closest('div,section,main,body')) || document;
    const inputs = Array.from(scope.querySelectorAll('input'));
    let candidate = null;
    for (const inp of inputs) {
      if (inp === pwEl) break;
      if (isUserInputCandidate(inp)) candidate = inp;
    }
    if (candidate) return candidate;
    return inputs.find((inp) => inp !== pwEl && isUserInputCandidate(inp)) || null;
  }

  function findStandaloneUsernameInputs() {
    return Array.from(document.querySelectorAll('input')).filter((el) => {
      if (!isUserInputCandidate(el)) return false;
      const ac = (el.autocomplete || '').toLowerCase();
      const name = (el.name || el.id || '').toLowerCase();
      return el.type === 'email' || ac.includes('username') || ac.includes('email') || /user|email|login/.test(name);
    });
  }

  function requestQuery() {
    if (queried) return;
    queried = true;
    post({ __petal_pw__: 1, kind: 'query' });
  }

  function ensureDropdown() {
    if (dropdownRoot) return;
    dropdownHost = document.createElement('div');
    dropdownHost.style.cssText = 'position:fixed;z-index:2147483647;pointer-events:none;display:none;';
    dropdownRoot = dropdownHost.attachShadow({ mode: 'closed' });
    const style = document.createElement('style');
    style.textContent = `
      .card{pointer-events:auto;min-width:220px;max-width:320px;background:#121217;border:1px solid rgba(255,255,255,0.14);border-radius:12px;padding:6px;box-shadow:0 12px 32px rgba(0,0,0,0.55);font-family:'Segoe UI',system-ui,sans-serif;color:#f0f0f5}
      .hdr{padding:4px 8px 6px;font-size:11px;font-weight:600;letter-spacing:.03em;color:#8c8c9e;text-transform:uppercase}
      .row{width:100%;display:flex;align-items:center;gap:10px;border:0;background:transparent;color:inherit;text-align:left;padding:8px 9px;border-radius:8px;cursor:pointer;font-size:13px}
      .row:hover{background:#1f202b}
      .av{flex:0 0 auto;width:26px;height:26px;border-radius:7px;background:#222330;color:#e4e4e7;display:grid;place-items:center;font-size:12px;font-weight:700}
      .txt{min-width:0;flex:1}
      .usr{display:block;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
      .sub{display:block;font-size:11px;color:#8c8c9e;letter-spacing:.08em}
    `;
    const card = document.createElement('div');
    card.className = 'card';
    const hdr = document.createElement('div');
    hdr.className = 'hdr';
    hdr.textContent = 'Petal saved logins';
    dropdownList = document.createElement('div');
    card.appendChild(hdr);
    card.appendChild(dropdownList);
    dropdownRoot.appendChild(style);
    dropdownRoot.appendChild(card);
    (document.documentElement || document.body).appendChild(dropdownHost);
  }

  function hideDropdown() {
    if (dropdownHost) dropdownHost.style.display = 'none';
  }

  function showDropdown(targetEl) {
    if (!targetEl || !matches.length) {
      hideDropdown();
      return;
    }
    ensureDropdown();
    const r = targetEl.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    dropdownList.innerHTML = '';
    for (const m of matches) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'row';
      const av = document.createElement('span');
      av.className = 'av';
      const label = m.username || '(no username)';
      av.textContent = (label[0] || '?').toUpperCase();
      const txt = document.createElement('span');
      txt.className = 'txt';
      const usr = document.createElement('span');
      usr.className = 'usr';
      usr.textContent = label;
      const sub = document.createElement('span');
      sub.className = 'sub';
      sub.textContent = '••••••••';
      txt.appendChild(usr);
      txt.appendChild(sub);
      btn.appendChild(av);
      btn.appendChild(txt);
      btn.addEventListener('mousedown', (ev) => {
        ev.preventDefault();
        activeInput = targetEl;
        post({ __petal_pw__: 1, kind: 'fill', id: m.id });
        hideDropdown();
      });
      dropdownList.appendChild(btn);
    }
    const top = Math.min(window.innerHeight - 160, r.bottom + 6);
    const left = Math.max(8, Math.min(window.innerWidth - 260, r.left));
    dropdownHost.style.top = `${Math.max(8, top)}px`;
    dropdownHost.style.left = `${left}px`;
    dropdownHost.style.display = 'block';
  }

  function applyFill(username, password) {
    const pws = findPasswordInputs();
    let pw = (activeInput && activeInput.type === 'password' ? activeInput : null) || pws[0] || null;
    let user = null;
    if (activeInput && isUserInputCandidate(activeInput)) {
      user = activeInput;
      if (!pw) {
        const scope = activeInput.form || document;
        pw = scope.querySelector('input[type="password"]');
      }
    } else if (pw) {
      user = findUsernameForPassword(pw);
    } else {
      user = findStandaloneUsernameInputs()[0] || null;
    }
    if (user && username) setNativeValue(user, username);
    if (pw && password) setNativeValue(pw, password);
  }

  function captureFromPasswordInput(pw) {
    if (!pw || !pw.value) return;
    const userEl = findUsernameForPassword(pw);
    const username = userEl ? (userEl.value || '').trim() : '';
    const password = pw.value;
    const key = `${username}\0${password}`;
    const now = Date.now();
    if (key === lastSubmitKey && now - lastSubmitAt < 1500) return;
    lastSubmitKey = key;
    lastSubmitAt = now;
    post({ __petal_pw__: 1, kind: 'submit', username, password });
  }

  function scan() {
    const pws = findPasswordInputs();
    const users = findStandaloneUsernameInputs();
    if (pws.length > 0 || users.length > 0) {
      requestQuery();
    }
    if (matches.length === 1 && !autoFilledOnce && pws.length > 0) {
      const pw = pws[0];
      const user = findUsernameForPassword(pw);
      if (!pw.value && (!user || !user.value)) {
        autoFilledOnce = true;
        activeInput = pw;
        post({ __petal_pw__: 1, kind: 'fill', id: matches[0].id });
      }
    }
  }

  wv.addEventListener('message', (evt) => {
    const msg = evt && evt.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.__petal_pw_reply__ === 1 && Array.isArray(msg.matches)) {
      matches = msg.matches;
      scan();
      if (activeInput && document.activeElement === activeInput && matches.length > 0) {
        showDropdown(activeInput);
      }
    } else if (msg.__petal_pw_fill__ === 1) {
      applyFill(msg.username || '', msg.password || '');
    }
  });

  document.addEventListener('focusin', (evt) => {
    const t = evt.target;
    if (!(t instanceof HTMLInputElement)) return;
    if (t.type === 'password' || isUserInputCandidate(t)) {
      activeInput = t;
      requestQuery();
      if (matches.length > 0) showDropdown(t);
    }
  }, true);

  document.addEventListener('focusout', () => {
    setTimeout(() => {
      if (!document.activeElement || !dropdownHost || !dropdownHost.contains(document.activeElement)) {
        hideDropdown();
      }
    }, 120);
  }, true);

  document.addEventListener('submit', (evt) => {
    const form = evt.target;
    if (!(form instanceof HTMLFormElement)) return;
    const pw = form.querySelector('input[type="password"]');
    if (pw) captureFromPasswordInput(pw);
  }, true);

  document.addEventListener('click', (evt) => {
    const btn = evt.target && evt.target.closest && evt.target.closest('button,input[type="submit"]');
    if (!btn) return;
    const scope = btn.form || btn.closest('div,section,main,body') || document;
    const pw = scope.querySelector('input[type="password"]');
    if (pw && pw.value) captureFromPasswordInput(pw);
  }, true);

  document.addEventListener('keydown', (evt) => {
    if (evt.key === 'Enter' && evt.target instanceof HTMLInputElement) {
      if (evt.target.type === 'password') {
        captureFromPasswordInput(evt.target);
      } else if (isUserInputCandidate(evt.target)) {
        const scope = evt.target.form || evt.target.closest('div,section,main,body') || document;
        const pw = scope.querySelector('input[type="password"]');
        if (pw && pw.value) captureFromPasswordInput(pw);
      }
    } else if (evt.key === 'Escape') {
      hideDropdown();
    }
  }, true);

  window.addEventListener('pagehide', () => {
    for (const pw of findPasswordInputs()) {
      if (pw.value) captureFromPasswordInput(pw);
    }
  });

  let scanTimer = null;
  const scheduleScan = () => {
    if (scanTimer) return;
    scanTimer = setTimeout(() => {
      scanTimer = null;
      scan();
    }, 150);
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', scheduleScan, { once: true });
  } else {
    scheduleScan();
  }

  const obs = new MutationObserver(scheduleScan);
  obs.observe(document.documentElement, { childList: true, subtree: true });
})();"#;

#[cfg(test)]
mod tests {
    use super::{AutofillMessage, parse_autofill_message};

    #[test]
    fn parses_tagged_autofill_messages_and_ignores_untagged() {
        assert_eq!(
            parse_autofill_message(r#"{"__petal_pw__":1,"kind":"query"}"#),
            Some(AutofillMessage::Query)
        );
        assert_eq!(
            parse_autofill_message(r#"{"__petal_pw__":1,"kind":"fill","id":42}"#),
            Some(AutofillMessage::FillRequest { credential_id: 42 })
        );
        assert_eq!(
            parse_autofill_message(
                r#"{"__petal_pw__":1,"kind":"submit","username":"alice@example.com","password":"p\"\\s"}"#
            ),
            Some(AutofillMessage::Submit {
                username: "alice@example.com".to_owned(),
                password: "p\"\\s".to_owned(),
            })
        );
        assert_eq!(
            parse_autofill_message(
                r#"{"__petal_pw__":1,"kind":"submit","username":"alice","password":""}"#
            ),
            None
        );
        assert_eq!(parse_autofill_message(r#"{"kind":"query"}"#), None);
        assert_eq!(parse_autofill_message(r#""petal-media-active""#), None);
    }
}
