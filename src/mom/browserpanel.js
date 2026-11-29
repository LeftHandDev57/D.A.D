// The MyOpenMath helper panel (web app): a live view of the helper's browser (src/mom/browserd.rs)
// that the teacher can watch and take over, with the course and assessment pickers and the Add
// buttons. window.dadBrowser.open({server, token, question, name}).
(function () {
  if (window.dadBrowser) return;
  var ID = 'dad_mom_helper';
  var css = '#' + ID + '{position:fixed;inset:0;z-index:40;display:flex;flex-direction:column;background:#f7f4ed;font:15px "Source Sans 3",system-ui,sans-serif;color:#241f16}'
    + '#' + ID + '[data-layout="pip"]{inset:auto 16px 16px auto;width:min(620px,calc(100vw - 32px));height:min(510px,calc(100dvh - 32px));border:1px solid #cbbfa8;border-radius:12px;overflow:hidden;box-shadow:0 10px 30px #241f1640}'
    + '#' + ID + '[data-layout="split"]{left:48%;border-left:1px solid #cbbfa8}'
    + '#vershion_canvas.dad-browser-split{width:48vw}'
    + '@media(max-width:759px){#' + ID + '[data-layout="split"]{inset:48% 0 0;border-left:0;border-top:1px solid #cbbfa8}#vershion_canvas.dad-browser-split{width:100vw;height:48vh}}'
    + '#' + ID + ' .bar{display:flex;flex-wrap:wrap;gap:6px;align-items:center;padding:7px 10px;border-bottom:1px solid #d8cfbf;background:#fffdf8}'
    + '#' + ID + ' .grow{flex:1 1 100%;min-width:0;overflow-wrap:anywhere}'
    + '#' + ID + ' button{font:600 15px "Source Sans 3",system-ui,sans-serif;padding:7px 16px;border-radius:10px;cursor:pointer;border:1px solid #cbbfa8;background:#fffdf8;color:#241f16}'
    + '#' + ID + ' .layouts{display:inline-flex;gap:3px;margin-left:auto}'
    + '#' + ID + ' .layouts button{padding:4px 8px}'
    + '#' + ID + ' button[aria-pressed="true"]{background:#e1ecdf;border-color:#758e72}'
    + '#' + ID + ' button.primary{background:#2d5e45;border-color:#2d5e45;color:#fff}'
    + '#' + ID + ' button:disabled{opacity:.5;cursor:default}'
    + '#' + ID + ' select{font:15px "Source Sans 3",system-ui,sans-serif;padding:6px 8px;border-radius:8px;border:1px solid #cbbfa8;background:#fff;max-width:280px}'
    + '#' + ID + ' .pill{padding:3px 12px;border-radius:999px;font-weight:700;font-size:13px}'
    + '#' + ID + ' .you{background:#fff1c2;color:#6b4e00}#' + ID + ' .helper{background:#dcefe3;color:#2d5e45}#' + ID + ' .nobody{background:#eee;color:#555}'
    + '#' + ID + ' .status{color:#5a4f3c}#' + ID + ' .bad{color:#a8322d;font-weight:600}#' + ID + ' .good{color:#2d5e45;font-weight:600}'
    + '#' + ID + ' .view{flex:1;min-height:0;position:relative;overflow:hidden;background:#e9e4da}'
    + '#' + ID + ' canvas{position:absolute;left:0;top:0;outline:none;background:#fff;box-shadow:0 1px 6px rgba(0,0,0,.15)}'
    + '#' + ID + ' textarea.keys{position:absolute;left:-9999px;top:0;width:1px;height:1px;opacity:0}';

  function el(tag, attrs, text) {
    var e = document.createElement(tag);
    for (var k in (attrs || {})) e.setAttribute(k, attrs[k]);
    if (text != null) e.textContent = text;
    return e;
  }

  function open(o) {
    close();
    if (!document.getElementById(ID + '_css')) { var s = el('style', { id: ID + '_css' }); s.textContent = css; document.head.appendChild(s); }
    var root = el('div', { id: ID, role: 'region', 'aria-label': 'MyOpenMath helper' });
    var appCanvas = document.getElementById('vershion_canvas');
    var appWasInert = appCanvas && appCanvas.inert;
    var bar1 = el('div', { class: 'bar' });
    var transfer = typeof o.question === 'string';
    var title = el('b', {}, o.name || 'MyOpenMath');
    var pill = el('span', { class: 'pill nobody' }, 'Connecting…');
    var ctl = el('button', { type: 'button' }, 'Take control');
    var status = el('span', { class: 'status grow' }, 'Connecting to the helper…');
    var closeBtn = el('button', { type: 'button' }, 'Close view');
    var stop = el('button', { type: 'button' }, 'Stop adding');
    var reconnect = el('button', { type: 'button' }, 'Reconnect view');
    var origin = el('span', {}, '');
    var layouts = el('div', { class: 'layouts', role: 'group', 'aria-label': 'Browser layout' });
    var modes = [
      ['pip', 'PiP', 'Picture-in-picture'],
      ['split', 'Split', 'Split workspace'],
      ['full', 'Full', 'Full workspace']
    ].map(function (mode) {
      var button = el('button', { type: 'button', title: mode[2] }, mode[1]);
      button.onclick = function () { setLayout(mode[0]); };
      layouts.appendChild(button);
      return [mode[0], button];
    });
    stop.hidden = reconnect.hidden = true;
    [title, layouts, closeBtn, pill, origin, ctl, stop, reconnect, status].forEach(function (x) { bar1.appendChild(x); });
    var bar2 = el('div', { class: 'bar' });
    var course = el('select', { 'aria-label': 'Course' }); course.appendChild(el('option', { value: '' }, 'Course: loading…'));
    var assess = el('select', { 'aria-label': 'Assessment' }); assess.appendChild(el('option', { value: '' }, 'Assessment'));
    var preview = el('button', { type: 'button' }, 'Preview in MyOpenMath');
    var add = el('button', { type: 'button', class: 'primary' }, 'Publish to selected assessment');
    preview.disabled = add.disabled = true;
    var working = false, awaitingLogin = false, connected = false;
    var pendingCourse = null;
    var attempted = new Set();
    var pendingAttachment = new Set();
    var result = el('span', { class: 'grow' });
    [course, assess, preview, add, result].forEach(function (x) { bar2.appendChild(x); });
    var view = el('div', { class: 'view' });
    var canvas = el('canvas', { tabindex: '0', 'aria-label': 'The MyOpenMath page' });
    var keys = el('textarea', { class: 'keys', 'aria-hidden': 'true', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' });
    view.appendChild(canvas); view.appendChild(keys);
    root.appendChild(bar1); if (transfer) root.appendChild(bar2); root.appendChild(view);
    document.body.appendChild(root);

    var ws = null, pageW = 1, pageH = 1, scale = 1, controller = 'nobody', lastMove = 0;
    var dpr = 1, lastViewport = '', resizeTimer;
    var ctx2d = canvas.getContext('2d');
    function send(v) { if (ws && ws.readyState === 1) ws.send(JSON.stringify(v)); }
    function setLayout(layout) {
      releasePointer();
      root.dataset.layout = layout;
      modes.forEach(function (mode) { mode[1].setAttribute('aria-pressed', String(mode[0] === layout)); });
      if (appCanvas) {
        appCanvas.classList.toggle('dad-browser-split', layout === 'split');
        appCanvas.inert = layout === 'full' || appWasInert;
      }
    }
    function viewport(type, reconnecting) {
      if (!ws || ws.readyState !== 1) return;
      if (type === 'resize' && !lastViewport) return;
      var size = view.getBoundingClientRect();
      var width = Math.max(1, Math.floor(size.width) - 8);
      var height = Math.max(1, Math.floor(size.height) - 8);
      dpr = Math.min(Math.max(window.devicePixelRatio || 1, 1), 3);
      var next = [width, height, dpr].join(':');
      if (type === 'resize' && next === lastViewport) return;
      lastViewport = next;
      send({ type: type, reconnecting: reconnecting, width: width, height: height, dpr: dpr });
    }
    function scheduleResize() {
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(function () { viewport('resize'); }, 90);
    }
    var observer = new ResizeObserver(scheduleResize);
    observer.observe(view);
    window.addEventListener('resize', scheduleResize);
    root._dispose = function () {
      observer.disconnect();
      clearTimeout(resizeTimer);
      window.removeEventListener('resize', scheduleResize);
      if (appCanvas) {
        appCanvas.classList.remove('dad-browser-split');
        appCanvas.inert = appWasInert;
      }
    };
    function setControl(c) {
      controller = c;
      pill.className = 'pill ' + c;
      pill.textContent = c === 'you' ? 'You have control' : c === 'helper' ? 'The helper is working' : 'Nobody is driving';
      ctl.textContent = awaitingLogin ? (transfer ? 'Continue transfer' : 'Finish connecting') : c === 'you' ? 'Release control' : 'Take control';
      if (c === 'you') canvas.focus();
    }
    function fill(sel, list, label) {
      sel.innerHTML = '';
      sel.appendChild(el('option', { value: '' }, list.length ? label : label + ' (none found)'));
      list.forEach(function (x) { sel.appendChild(el('option', { value: String(x.id) }, x.name)); });
    }
    function targetKey() { return course.value + ':' + assess.value; }
    function ready() {
      stop.hidden = !working;
      stop.textContent = awaitingLogin ? "Cancel transfer" : "Stop adding";
      course.disabled = assess.disabled = working;
      preview.disabled = working || !(course.value && assess.value);
      add.disabled = preview.disabled || attempted.has(targetKey());
      add.textContent = pendingAttachment.has(targetKey()) ? 'Retry attachment' : 'Publish to selected assessment';
    }

    function loadAssessments(cid) {
      if (working) { pendingCourse = cid; return; }
      fill(assess, [], 'Assessment: loading…');
      send({ type: 'assessments', cid: cid });
    }

    ctl.onclick = function () {
      releasePointer();
      send({ type: awaitingLogin ? 'continue' : controller === 'you' ? 'release' : 'take' });
    };
    stop.onclick = function () { send({ type: 'stop' }); };
    closeBtn.onclick = close;
    course.onchange = function () {
      o.course = +course.value;
      o.assessment = null;
      fill(assess, [], 'Assessment');
      ready();
      if (o.course) loadAssessments(o.course);
    };
    assess.onchange = function () {
      o.assessment = +assess.value || null;
      ready();
      if (o.onTarget) o.onTarget(+course.value, o.assessment || 0);
    };
    function openEditor(publish) {
      if (!transfer) return;
      result.textContent = ''; result.className = 'grow';
      if (publish) attempted.add(targetKey());
      working = true;
      ready();
      send({ type: 'add', cid: +course.value, aid: +assess.value, question: o.question, save: publish });
    }
    preview.onclick = function () { openEditor(false); };
    add.onclick = function () { openEditor(true); };

    var url = String(o.server).replace(/\/$/, '') + '/browser?token=' + encodeURIComponent(o.token || '');
    function connect(reconnecting) {
      reconnect.hidden = true;
      ctl.disabled = stop.disabled = true;
      status.textContent = 'Connecting to the helper…';
      try { ws = new WebSocket(url); } catch (e) { reconnect.hidden = false; status.textContent = 'Could not connect: ' + e.message; status.className = 'bad grow'; return; }
      var socket = ws;
      lastViewport = '';
      socket.binaryType = 'arraybuffer';
      socket.onopen = function () {
        // Measured after layout, so the page is exactly the panel's size and is never rescaled.
        requestAnimationFrame(function () {
          if (socket !== ws) return;
          viewport('hello', reconnecting);
        });
      };
      socket.onclose = function () {
        heldPointer = null;
        reconnect.hidden = false;
        ctl.disabled = stop.disabled = true;
        course.disabled = assess.disabled = preview.disabled = add.disabled = true;
        status.textContent = 'The helper connection closed. Reconnect to check the current transfer.';
        status.className = 'bad grow';
      };
      socket.onerror = function () { status.textContent = 'Could not connect to MyOpenMath. Check your access code or contact your D.A.D. administrator.'; status.className = 'bad grow'; };
      socket.onmessage = function (ev) {
        if (socket !== ws) return;
        if (typeof ev.data !== 'string') {
          if (ev.data.byteLength <= 8) { send({ type: 'ack' }); return; }
          var dv = new DataView(ev.data);
          var bytes = new Uint8Array(ev.data, 8);
          var blob = new Blob([bytes], { type: bytes[0] === 137 ? 'image/png' : 'image/jpeg' });
          createImageBitmap(blob).then(function (img) {
            if (socket !== ws) { img.close(); return; }
            pageW = dv.getFloat32(0, true) || pageW; pageH = dv.getFloat32(4, true) || pageH;
            var box = view.getBoundingClientRect();
            // Never enlarge: 1 CSS pixel of page = 1 CSS pixel of panel unless the panel is smaller.
            scale = Math.max(0, Math.min((box.width - 8) / pageW, (box.height - 8) / pageH, 1));
            var w = pageW * scale, h = pageH * scale;
            var bw = Math.round(w * dpr), bh = Math.round(h * dpr);
            if (canvas.width !== bw || canvas.height !== bh) { canvas.width = bw; canvas.height = bh; }
            canvas.style.width = w + 'px'; canvas.style.height = h + 'px';
            canvas.style.left = Math.round((box.width - w) / 2) + 'px'; canvas.style.top = '4px';
            ctx2d.imageSmoothingQuality = 'high';
            ctx2d.drawImage(img, 0, 0, bw, bh);
            img.close();
            send({ type: 'ack' });
          }, function () { if (socket === ws) send({ type: 'ack' }); });
          return;
        }
        var m = JSON.parse(ev.data);
        if (m.type === 'control') setControl(m.controller);
        else if (m.type === 'state') {
          connected = true;
          working = m.busy;
          awaitingLogin = m.awaitingLogin;
          if ('origin' in m) origin.textContent = m.origin || '';
          ctl.disabled = stop.disabled = false;
          setControl(controller);
          ready();
          if (!working && pendingCourse !== null) {
            var cid = pendingCourse;
            pendingCourse = null;
            loadAssessments(cid);
          }
        } else if (m.type === 'status') { status.textContent = transfer ? m.line : m.line.replaceAll('Continue transfer', 'Finish connecting');
          status.className = 'status grow'; }
        else if (m.type === 'error') { working = false; ready(); status.textContent = m.message; status.className = 'bad grow'; }
        else if (m.type === 'courses') {
          if (!transfer) {
            status.textContent = 'Connected to MyOpenMath.';
            status.className = 'good grow';
            return;
          }
          fill(course, m.list, 'Pick a course');
          if (o.course && m.list.some(function (c) { return c.id === o.course; })) {
            course.value = String(o.course);
            if (assess.options.length <= 1) loadAssessments(o.course);
          }
        } else if (m.type === 'assessments' && String(m.cid) === course.value) {
          fill(assess, m.list, 'Pick an assessment');
          if (o.assessment && m.list.some(function (a) { return a.id === o.assessment; })) assess.value = String(o.assessment);
          ready();
          if (o.onTarget) o.onTarget(+course.value, +assess.value || 0);
        } else if (m.type === 'added') {
          if (m.stopped) attempted.delete(targetKey());
          if (m.retryAttachment) {
            attempted.delete(targetKey());
            pendingAttachment.add(targetKey());
          } else if (m.ok && attempted.has(targetKey())) {
            pendingAttachment.delete(targetKey());
          }
          working = false;
          ready();
          result.textContent = (m.ok ? '✔ ' : '') + m.message;
          result.className = (m.ok ? 'good' : 'bad') + ' grow';
        }
      };

      root._ws = ws;
      root._releasePointer = releasePointer;
    }
    reconnect.onclick = function () { connect(connected); };

    // ---- the teacher's input, in page pixels ----
    // Pointer ownership and release adapted from Nod (Copyright 2026 n8n GmbH).
    // SPDX-License-Identifier: Apache-2.0
    // https://github.com/n8n-io/nod/blob/4178ac0f7e712dd3c1e392e0161aec81af8beb64/src/web/components/browser-handoff.tsx
    var heldPointer = null;
    setLayout('pip');
    connect(false);
    function at(e) {
      var r = canvas.getBoundingClientRect();
      if (!r.width || !r.height) return null;
      var x = (e.clientX - r.left) / scale, y = (e.clientY - r.top) / scale;
      return x < 0 || x > pageW || y < 0 || y > pageH ? null : { x: x, y: y };
    }
    function releasePointer(point) {
      var held = heldPointer;
      heldPointer = null;
      if (!held) return;
      var target = point || held;
      send({ type: 'mouse', kind: 'up', x: target.x, y: target.y, button: held.button, clicks: held.clicks });
    }
    canvas.addEventListener('pointerdown', function (e) {
      var point = at(e), button = ['left', 'middle', 'right'][e.button];
      if (!point || !button || heldPointer || ctl.disabled || controller === 'helper') return;
      keys.focus();
      heldPointer = { id: e.pointerId, x: point.x, y: point.y, button: button, clicks: e.detail || 1 };
      canvas.setPointerCapture(e.pointerId);
      send({ type: 'mouse', kind: 'down', x: point.x, y: point.y, button: button, clicks: heldPointer.clicks });
      e.preventDefault();
    });
    canvas.addEventListener('pointerup', function (e) {
      if (heldPointer && heldPointer.id === e.pointerId) releasePointer(at(e));
    });
    function cancelPointer(e) {
      if (heldPointer && heldPointer.id === e.pointerId) releasePointer();
    }
    canvas.addEventListener('pointercancel', cancelPointer);
    canvas.addEventListener('lostpointercapture', cancelPointer);
    canvas.addEventListener('pointermove', function (e) {
      if (controller !== 'you' || (heldPointer && heldPointer.id !== e.pointerId)) return;
      var point = at(e);
      if (!point) return;
      if (heldPointer) { heldPointer.x = point.x; heldPointer.y = point.y; }
      var now = Date.now(); if (now - lastMove < 33) return; lastMove = now;
      send({ type: 'mouse', kind: 'move', x: point.x, y: point.y, button: heldPointer && heldPointer.button });
    });
    canvas.addEventListener('wheel', function (e) { var p = at(e); if (!p) return; send({ type: 'wheel', x: p.x, y: p.y, dx: e.deltaX, dy: e.deltaY }); e.preventDefault(); }, { passive: false });
    canvas.addEventListener('contextmenu', function (e) { e.preventDefault(); });
    var special = /^(Enter|Backspace|Tab|Escape|Delete|ArrowLeft|ArrowUp|ArrowRight|ArrowDown|Home|End|PageUp|PageDown)$/;
    function mods(e) { return (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0); }
    keys.addEventListener('keydown', function (e) {
      if (special.test(e.key)) { send({ type: 'key', key: e.key, down: true, modifiers: mods(e) }); e.preventDefault(); }
      else if ((e.ctrlKey || e.metaKey) && /^[acxyz]$/i.test(e.key)) { send({ type: 'key', key: e.key, down: true, modifiers: mods(e) }); }
    });
    keys.addEventListener('keyup', function (e) { if (special.test(e.key)) { send({ type: 'key', key: e.key, down: false, modifiers: mods(e) }); e.preventDefault(); } });
    keys.addEventListener('input', function () { if (keys.value) { send({ type: 'text', text: keys.value }); keys.value = ''; } });
    keys.addEventListener('paste', function (e) { var t = (e.clipboardData || window.clipboardData).getData('text'); if (t) send({ type: 'text', text: t }); e.preventDefault(); });
    root.addEventListener('keydown', function (e) { if (e.key === 'Escape' && document.activeElement !== keys) close(); });
  }

  function close() {
    var r = document.getElementById(ID);
    if (r) {
      try { r._releasePointer && r._releasePointer(); r._ws && r._ws.close(); } catch (e) {}
      r._dispose && r._dispose();
      r.remove();
    }
  }

  window.dadBrowser = { open: open, close: close };
})();
