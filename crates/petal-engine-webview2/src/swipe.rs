//! Trackpad swipe back/forward gesture detection and animation bridge for `WebView2`.

/// Incoming swipe-navigation message posted by [`SWIPE_NAV_SCRIPT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwipeMessage {
    /// Document initialized (or restored from `BFCache`) and requests current back/forward flags.
    Ready,
    /// User completed a trackpad horizontal swipe gesture to navigate history.
    Navigate {
        /// `false` for previous page (`GoBack`), `true` for following page (`GoForward`).
        forward: bool,
    },
}

/// Parses a JSON message posted by [`SWIPE_NAV_SCRIPT`].
///
/// Requires the `"__petal_swipe__":1` envelope marker so arbitrary site `postMessage`
/// payloads are ignored.
pub(crate) fn parse_swipe_message(raw_json: &str) -> Option<SwipeMessage> {
    let trimmed = raw_json.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    if extract_json_i64(trimmed, "__petal_swipe__") != Some(1) {
        return None;
    }
    let kind = extract_json_string(trimmed, "kind")?;
    match kind.as_str() {
        "ready" => Some(SwipeMessage::Ready),
        "navigate" => match extract_json_string(trimmed, "dir")?.as_str() {
            "back" => Some(SwipeMessage::Navigate { forward: false }),
            "forward" => Some(SwipeMessage::Navigate { forward: true }),
            _ => None,
        },
        _ => None,
    }
}

/// Serializes the tab's current back/forward availability for [`SWIPE_NAV_SCRIPT`].
pub(crate) fn serialize_swipe_state_json(can_go_back: bool, can_go_forward: bool) -> String {
    format!(
        r#"{{"__petal_swipe_state__":1,"canGoBack":{can_go_back},"canGoForward":{can_go_forward}}}"#
    )
}

/// Serializes an incoming swipe-arrival animation trigger for [`SWIPE_NAV_SCRIPT`].
pub(crate) fn serialize_swipe_enter_json(forward: bool) -> String {
    format!(r#"{{"__petal_swipe_enter__":1,"forward":{forward}}}"#)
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
    for ch in chars {
        if ch == '"' {
            return Some(out);
        }
        if !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-' {
            return None;
        }
        out.push(ch);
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

/// Document-start script injected into `WebView2` tabs for Precision Touchpad
/// horizontal swipe back/forward navigation with a Petal-styled edge medallion,
/// SVG progress ring, and elastic page-slide animation.
pub(crate) const SWIPE_NAV_SCRIPT: &str = r"(() => {
  if (window !== window.top) return;
  const wv = window.chrome && window.chrome.webview;
  if (!wv || typeof wv.postMessage !== 'function') return;
  if (window.__petalSwipeInstalled) return;
  window.__petalSwipeInstalled = true;

  const ENGAGE_X = 48;
  const CANCEL_Y = 12;
  const THRESHOLD_PX = 440;
  const INSTANT_COMMIT_PX = 700;
  const MAX_VISUAL_PX = 660;
  const MAX_PX_PER_MS = 3.2;
  const INERTIA_DECAY_RATIO = 0.95;
  const INERTIA_DECAY_STREAK = 3;
  const INERTIA_DAMPING = 0.2;
  const IDLE_RELEASE_MS = 95;
  const INERTIA_UNLOCK_MS = 240;
  const RING_CIRCUMFERENCE = 119.38;

  let canGoBack = false;
  let canGoForward = false;
  let phase = 'idle'; // 'idle' | 'pending' | 'dragging' | 'settling' | 'locked'
  let dir = 0; // -1 = back (swipe right, deltaX < 0), +1 = forward (swipe left, deltaX > 0)
  let accX = 0;
  let accY = 0;
  let dragPx = 0;
  let prevStep = 0;
  let peakStep = 0;
  let decayStreak = 0;
  let eventCount = 0;
  let lastWheelAt = 0;
  let blockedUntilIdle = false;
  let canSlidePage = false;
  let savedDocTransform = '';
  let savedDocTransition = '';
  let savedDocWillChange = '';
  let hasSavedDocStyle = false;
  let idleTimer = 0;
  let cleanupTimer = 0;
  let rafId = 0;

  let host = null;
  let scrim = null;
  let pill = null;
  let ringArc = null;
  let arrowBack = null;
  let arrowFwd = null;

  function isReducedMotion() {
    return !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  }

  function ensureOverlay() {
    if (host && host.isConnected) return true;
    const rootEl = document.documentElement;
    if (!rootEl) return false;
    host = document.createElement('div');
    host.style.cssText =
      'all:initial;position:fixed;inset:0;pointer-events:none;z-index:2147483647;overflow:hidden;display:none;';
    const shadow = host.attachShadow({ mode: 'closed' });
    const style = document.createElement('style');
    style.textContent = `
      .scrim{position:absolute;top:0;bottom:0;width:150px;opacity:0;pointer-events:none;will-change:opacity}
      .scrim.left{left:0;background:linear-gradient(90deg,rgba(110,123,242,0.22) 0%,rgba(10,10,14,0.34) 28%,rgba(10,10,14,0) 100%)}
      .scrim.right{right:0;background:linear-gradient(270deg,rgba(110,123,242,0.22) 0%,rgba(10,10,14,0.34) 28%,rgba(10,10,14,0) 100%)}
      .pill{position:absolute;top:50%;width:48px;height:48px;border-radius:999px;display:flex;align-items:center;justify-content:center;background:rgba(18,18,23,0.92);border:1px solid rgba(255,255,255,0.13);box-shadow:0 12px 30px rgba(0,0,0,0.58);backdrop-filter:blur(12px);-webkit-backdrop-filter:blur(12px);color:#F0F0F5;will-change:transform,opacity;transition:background-color 120ms ease,border-color 120ms ease,box-shadow 120ms ease}
      .pill.left{left:0}
      .pill.right{right:0}
      .pill.armed{background:rgba(110,123,242,0.96);border-color:rgba(255,255,255,0.32);box-shadow:0 0 24px rgba(110,123,242,0.58),0 10px 26px rgba(0,0,0,0.45);color:#FFFFFF}
      .ring{position:absolute;inset:0;width:48px;height:48px;transform:rotate(-90deg)}
      .ring-track{fill:none;stroke:rgba(255,255,255,0.08);stroke-width:2.5}
      .ring-arc{fill:none;stroke:#6E7BF2;stroke-width:2.5;stroke-linecap:round;stroke-dasharray:119.38;stroke-dashoffset:119.38}
      .pill.armed .ring-arc{stroke:#FFFFFF}
      .arrow{width:20px;height:20px;position:relative;z-index:1;transition:transform 120ms cubic-bezier(0.22,1,0.36,1)}
    `;
    scrim = document.createElement('div');
    scrim.className = 'scrim left';
    pill = document.createElement('div');
    pill.className = 'pill left';

    const svgNs = 'http://www.w3.org/2000/svg';
    const ring = document.createElementNS(svgNs, 'svg');
    ring.setAttribute('class', 'ring');
    ring.setAttribute('viewBox', '0 0 48 48');
    const track = document.createElementNS(svgNs, 'circle');
    track.setAttribute('class', 'ring-track');
    track.setAttribute('cx', '24');
    track.setAttribute('cy', '24');
    track.setAttribute('r', '19');
    ringArc = document.createElementNS(svgNs, 'circle');
    ringArc.setAttribute('class', 'ring-arc');
    ringArc.setAttribute('cx', '24');
    ringArc.setAttribute('cy', '24');
    ringArc.setAttribute('r', '19');
    ring.appendChild(track);
    ring.appendChild(ringArc);

    arrowBack = document.createElementNS(svgNs, 'svg');
    arrowBack.setAttribute('class', 'arrow');
    arrowBack.setAttribute('viewBox', '0 0 24 24');
    arrowBack.setAttribute('fill', 'none');
    arrowBack.setAttribute('stroke', 'currentColor');
    arrowBack.setAttribute('stroke-width', '2.25');
    arrowBack.setAttribute('stroke-linecap', 'round');
    arrowBack.setAttribute('stroke-linejoin', 'round');
    const pBack = document.createElementNS(svgNs, 'path');
    pBack.setAttribute('d', 'M15 18l-6-6 6-6');
    arrowBack.appendChild(pBack);

    arrowFwd = document.createElementNS(svgNs, 'svg');
    arrowFwd.setAttribute('class', 'arrow');
    arrowFwd.setAttribute('viewBox', '0 0 24 24');
    arrowFwd.setAttribute('fill', 'none');
    arrowFwd.setAttribute('stroke', 'currentColor');
    arrowFwd.setAttribute('stroke-width', '2.25');
    arrowFwd.setAttribute('stroke-linecap', 'round');
    arrowFwd.setAttribute('stroke-linejoin', 'round');
    const pFwd = document.createElementNS(svgNs, 'path');
    pFwd.setAttribute('d', 'M9 18l6-6-6-6');
    arrowFwd.appendChild(pFwd);

    pill.appendChild(ring);
    pill.appendChild(arrowBack);
    pill.appendChild(arrowFwd);
    shadow.appendChild(style);
    shadow.appendChild(scrim);
    shadow.appendChild(pill);
    rootEl.appendChild(host);
    return true;
  }

  function saveDocStyle() {
    if (hasSavedDocStyle || !document.documentElement) return;
    const s = document.documentElement.style;
    savedDocTransform = s.transform || '';
    savedDocTransition = s.transition || '';
    savedDocWillChange = s.willChange || '';
    hasSavedDocStyle = true;
  }

  function restoreDocStyle() {
    if (!hasSavedDocStyle || !document.documentElement) return;
    const s = document.documentElement.style;
    s.transform = savedDocTransform;
    s.transition = savedDocTransition;
    s.willChange = savedDocWillChange;
    hasSavedDocStyle = false;
  }

  function showOverlayForDir(swipeDir) {
    if (!ensureOverlay()) return;
    clearTimeout(cleanupTimer);
    const isBack = swipeDir < 0;
    scrim.className = isBack ? 'scrim left' : 'scrim right';
    pill.className = isBack ? 'pill left' : 'pill right';
    pill.style.transition = 'background-color 120ms ease,border-color 120ms ease,box-shadow 120ms ease';
    scrim.style.transition = 'none';
    arrowBack.style.display = isBack ? 'block' : 'none';
    arrowFwd.style.display = isBack ? 'none' : 'block';
    host.style.display = 'block';
    canSlidePage = window.scrollY < 4 && !isReducedMotion();
    if (canSlidePage) {
      saveDocStyle();
      const s = document.documentElement.style;
      s.transition = 'none';
      s.willChange = 'transform';
    }
  }

  function drawFrame() {
    rafId = 0;
    if (phase !== 'dragging' || !host) return;
    const clamped = Math.min(MAX_VISUAL_PX, Math.max(0, dragPx));
    const p = Math.min(1, clamped / THRESHOLD_PX);
    const armed = dragPx >= THRESHOLD_PX;
    const over = Math.max(0, clamped - THRESHOLD_PX) / (MAX_VISUAL_PX - THRESHOLD_PX);
    const eased = 1 - Math.pow(1 - p, 1.5);
    const edgeOffset = -56 + eased * 78 + over * 10;
    const scale = armed ? 1.09 : 0.78 + 0.22 * eased;
    const isBack = dir < 0;
    const tx = isBack ? edgeOffset : -edgeOffset;
    pill.style.transform = `translate3d(${tx.toFixed(1)}px, -50%, 0) scale(${scale.toFixed(3)})`;
    pill.style.opacity = Math.min(1, 0.35 + p * 0.65).toFixed(3);
    pill.classList.toggle('armed', armed);
    ringArc.style.strokeDashoffset = (RING_CIRCUMFERENCE * (1 - p)).toFixed(2);
    scrim.style.opacity = Math.min(1, p * 0.92).toFixed(3);

    if (canSlidePage && document.documentElement) {
      const pageShift = -dir * (eased * 26 + over * 8);
      document.documentElement.style.transform = `translate3d(${pageShift.toFixed(1)}px, 0, 0)`;
    }
  }

  function scheduleDraw() {
    if (!rafId) rafId = requestAnimationFrame(drawFrame);
  }

  function hideImmediate() {
    if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    clearTimeout(cleanupTimer);
    if (host) host.style.display = 'none';
    restoreDocStyle();
  }

  function cancelSwipe() {
    if (phase !== 'dragging' && phase !== 'pending') {
      phase = 'idle';
      return;
    }
    if (phase === 'pending') {
      phase = 'idle';
      accX = 0;
      accY = 0;
      prevStep = 0;
      peakStep = 0;
      decayStreak = 0;
      return;
    }
    phase = 'settling';
    prevStep = 0;
    peakStep = 0;
    decayStreak = 0;
    const isBack = dir < 0;
    if (host && pill && scrim) {
      if (isReducedMotion()) {
        hideImmediate();
        phase = 'idle';
        return;
      }
      const offX = isBack ? -64 : 64;
      pill.classList.remove('armed');
      pill.style.transition =
        'transform 180ms cubic-bezier(0.22,1,0.36,1),opacity 160ms ease,background-color 120ms ease';
      pill.style.transform = `translate3d(${offX}px, -50%, 0) scale(0.75)`;
      pill.style.opacity = '0';
      scrim.style.transition = 'opacity 180ms ease';
      scrim.style.opacity = '0';
      if (canSlidePage && document.documentElement) {
        const s = document.documentElement.style;
        s.transition = 'transform 180ms cubic-bezier(0.22,1,0.36,1)';
        s.transform = 'translate3d(0px, 0, 0)';
      }
      clearTimeout(cleanupTimer);
      cleanupTimer = setTimeout(() => {
        hideImmediate();
        if (phase === 'settling') phase = 'idle';
      }, 190);
    } else {
      phase = 'idle';
    }
  }

  function commitSwipe() {
    const forward = dir > 0;
    const isBack = dir < 0;
    phase = 'locked';
    blockedUntilIdle = true;
    prevStep = 0;
    peakStep = 0;
    decayStreak = 0;
    clearTimeout(idleTimer);
    wv.postMessage({
      __petal_swipe__: 1,
      kind: 'navigate',
      dir: forward ? 'forward' : 'back',
    });

    if (host && pill && scrim && !isReducedMotion()) {
      const slideOutX = isBack ? 42 : -42;
      pill.classList.add('armed');
      pill.style.transition = 'transform 170ms cubic-bezier(0.22,1,0.36,1),opacity 170ms ease';
      pill.style.transform = `translate3d(${slideOutX}px, -50%, 0) scale(1.22)`;
      pill.style.opacity = '0';
      scrim.style.transition = 'opacity 170ms ease';
      scrim.style.opacity = '0';
      if (canSlidePage && document.documentElement) {
        const s = document.documentElement.style;
        s.transition = 'transform 170ms cubic-bezier(0.22,1,0.36,1)';
        s.transform = `translate3d(${-dir * 72}px, 0, 0)`;
      }
      clearTimeout(cleanupTimer);
      cleanupTimer = setTimeout(() => {
        hideImmediate();
      }, 260);
    } else {
      hideImmediate();
    }
  }

  function playEnterAnimation(forward) {
    if (isReducedMotion() || !document.documentElement) return;
    if (ensureOverlay()) {
      clearTimeout(cleanupTimer);
      const fromLeft = !forward;
      scrim.className = fromLeft ? 'scrim left' : 'scrim right';
      scrim.style.transition = 'none';
      scrim.style.opacity = '0.7';
      pill.style.opacity = '0';
      host.style.display = 'block';
      requestAnimationFrame(() => {
        if (!scrim) return;
        scrim.style.transition = 'opacity 200ms ease-out';
        scrim.style.opacity = '0';
      });
    }
    if (window.scrollY < 4) {
      saveDocStyle();
      const s = document.documentElement.style;
      const startX = forward ? 28 : -28;
      s.transition = 'none';
      s.willChange = 'transform';
      s.transform = `translate3d(${startX}px, 0, 0)`;
      void document.documentElement.offsetWidth;
      s.transition = 'transform 190ms cubic-bezier(0.22,1,0.36,1)';
      s.transform = 'translate3d(0px, 0, 0)';
    }
    clearTimeout(cleanupTimer);
    cleanupTimer = setTimeout(() => {
      hideImmediate();
    }, 210);
  }

  function canScrollHorizontally(target, swipeDir) {
    let el = target && target.nodeType === 1 ? target : target && target.parentElement;
    while (el) {
      const cs = getComputedStyle(el);
      if (
        (cs.overscrollBehaviorX === 'none' || cs.overscrollBehaviorX === 'contain') &&
        (el === document.documentElement ||
          el === document.body ||
          el.scrollWidth > el.clientWidth + 1)
      ) {
        return true;
      }
      if (
        (cs.overflowX === 'auto' || cs.overflowX === 'scroll' || cs.overflowX === 'overlay') &&
        el.scrollWidth > el.clientWidth + 1
      ) {
        if (swipeDir < 0 && el.scrollLeft > 1) return true;
        if (swipeDir > 0 && el.scrollLeft + el.clientWidth < el.scrollWidth - 1) return true;
      }
      el = el.parentElement;
    }
    const root = document.scrollingElement || document.documentElement;
    if (root && root.scrollWidth > root.clientWidth + 1) {
      if (swipeDir < 0 && root.scrollLeft > 1) return true;
      if (swipeDir > 0 && root.scrollLeft + root.clientWidth < root.scrollWidth - 1) return true;
    }
    return false;
  }

  function onWheelIdle() {
    idleTimer = 0;
    if (phase === 'pending') {
      phase = 'idle';
      accX = 0;
      accY = 0;
    } else if (phase === 'dragging') {
      if (dragPx >= THRESHOLD_PX) {
        commitSwipe();
      } else {
        cancelSwipe();
      }
    }
  }

  function onWheel(e) {
    const now = performance.now();
    const gap = now - lastWheelAt;
    lastWheelAt = now;

    if (gap > INERTIA_UNLOCK_MS) {
      blockedUntilIdle = false;
      if (phase === 'locked') phase = 'idle';
    }

    clearTimeout(idleTimer);
    idleTimer = setTimeout(onWheelIdle, IDLE_RELEASE_MS);

    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || e.deltaMode !== 0) {
      if (phase === 'pending' || phase === 'dragging') cancelSwipe();
      return;
    }

    if (blockedUntilIdle || phase === 'locked' || phase === 'settling') return;

    const dx = e.deltaX || 0;
    const dy = e.deltaY || 0;
    const dtMs = Math.min(40, Math.max(4, gap > 0 ? gap : 16));
    const maxStep = dtMs * MAX_PX_PER_MS;

    if (phase === 'idle') {
      if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return;
      if (Math.abs(dy) > Math.abs(dx) * 1.15 && Math.abs(dy) > 3) {
        blockedUntilIdle = true;
        return;
      }
      phase = 'pending';
      accX = dx;
      accY = dy;
      eventCount = 1;
      return;
    }

    if (phase === 'pending') {
      accX += dx;
      accY += dy;
      eventCount += 1;
      if (Math.abs(accY) > CANCEL_Y && Math.abs(accY) >= Math.abs(accX) * 0.7) {
        blockedUntilIdle = true;
        phase = 'idle';
        accX = 0;
        accY = 0;
        return;
      }
      if (
        Math.abs(accX) >= ENGAGE_X &&
        Math.abs(accX) > Math.abs(accY) * 2.0 &&
        eventCount >= 3
      ) {
        const nextDir = accX < 0 ? -1 : 1;
        if ((nextDir < 0 && !canGoBack) || (nextDir > 0 && !canGoForward)) {
          blockedUntilIdle = true;
          phase = 'idle';
          return;
        }
        if (canScrollHorizontally(e.target, nextDir)) {
          blockedUntilIdle = true;
          phase = 'idle';
          return;
        }
        dir = nextDir;
        phase = 'dragging';
        dragPx = Math.min(maxStep, Math.max(0, Math.abs(accX) - ENGAGE_X));
        prevStep = 0;
        peakStep = 0;
        decayStreak = 0;
        showOverlayForDir(dir);
        scheduleDraw();
      }
      return;
    }

    if (phase === 'dragging') {
      if (Math.abs(dy) > Math.abs(dx) * 2.6 && dragPx < 120 && Math.abs(dy) > 18) {
        blockedUntilIdle = true;
        cancelSwipe();
        return;
      }
      const signed = dx * dir;
      if (signed > 0) {
        if (
          prevStep > 0 &&
          (signed <= prevStep * INERTIA_DECAY_RATIO ||
            (decayStreak >= INERTIA_DECAY_STREAK &&
              signed <= prevStep &&
              signed < peakStep * 0.6))
        ) {
          decayStreak += 1;
        } else {
          decayStreak = 0;
        }
        prevStep = signed;
        if (signed > peakStep) peakStep = signed;
        let contrib = Math.min(signed, maxStep);
        if (decayStreak >= INERTIA_DECAY_STREAK) {
          contrib *= INERTIA_DAMPING;
        }
        dragPx += contrib;
      } else if (signed < 0) {
        decayStreak = 0;
        prevStep = 0;
        peakStep = 0;
        dragPx = Math.max(0, dragPx + signed);
        if (dragPx <= 0 && signed < -4) {
          cancelSwipe();
          return;
        }
      }
      if (dragPx >= INSTANT_COMMIT_PX) {
        commitSwipe();
      } else {
        scheduleDraw();
      }
    }
  }

  function resetAll() {
    clearTimeout(idleTimer);
    idleTimer = 0;
    phase = 'idle';
    dir = 0;
    accX = 0;
    accY = 0;
    dragPx = 0;
    prevStep = 0;
    peakStep = 0;
    decayStreak = 0;
    eventCount = 0;
    blockedUntilIdle = false;
    hideImmediate();
  }

  wv.addEventListener('message', (event) => {
    const d = event && event.data;
    if (!d || typeof d !== 'object') return;
    if (d.__petal_swipe_state__ === 1) {
      canGoBack = !!d.canGoBack;
      canGoForward = !!d.canGoForward;
    } else if (d.__petal_swipe_enter__ === 1) {
      resetAll();
      playEnterAnimation(!!d.forward);
    }
  });

  window.addEventListener('wheel', onWheel, { passive: true });
  window.addEventListener('pagehide', resetAll);
  window.addEventListener('pageshow', () => {
    resetAll();
    wv.postMessage({ __petal_swipe__: 1, kind: 'ready' });
  });

  wv.postMessage({ __petal_swipe__: 1, kind: 'ready' });
})();";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ready_and_directional_navigate_messages() {
        assert_eq!(
            parse_swipe_message(r#"{"__petal_swipe__":1,"kind":"ready"}"#),
            Some(SwipeMessage::Ready)
        );
        assert_eq!(
            parse_swipe_message(r#"{"__petal_swipe__":1,"kind":"navigate","dir":"back"}"#),
            Some(SwipeMessage::Navigate { forward: false })
        );
        assert_eq!(
            parse_swipe_message(r#"{"__petal_swipe__":1,"kind":"navigate","dir":"forward"}"#),
            Some(SwipeMessage::Navigate { forward: true })
        );
        assert_eq!(
            parse_swipe_message(r#"{"__petal_pw__":1,"kind":"query"}"#),
            None
        );
        assert_eq!(
            parse_swipe_message(r#"{"__petal_swipe__":1,"kind":"navigate","dir":"up"}"#),
            None
        );
    }

    #[test]
    fn serializes_state_and_enter_payloads() {
        assert_eq!(
            serialize_swipe_state_json(true, false),
            r#"{"__petal_swipe_state__":1,"canGoBack":true,"canGoForward":false}"#
        );
        assert_eq!(
            serialize_swipe_enter_json(true),
            r#"{"__petal_swipe_enter__":1,"forward":true}"#
        );
    }

    #[test]
    fn swipe_script_requires_full_trackpad_travel_and_damps_inertia() {
        assert!(SWIPE_NAV_SCRIPT.contains("const ENGAGE_X = 48;"));
        assert!(SWIPE_NAV_SCRIPT.contains("const THRESHOLD_PX = 440;"));
        assert!(SWIPE_NAV_SCRIPT.contains("const INSTANT_COMMIT_PX = 700;"));
        assert!(SWIPE_NAV_SCRIPT.contains("const MAX_PX_PER_MS = 3.2;"));
        assert!(SWIPE_NAV_SCRIPT.contains("const INERTIA_DAMPING = 0.2;"));
    }
}
