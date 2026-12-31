// network_tool web UI — vanilla JS, zero dependencies, polls the local API.

const MAX_POINTS = 90;
const POLL_MS = 2000;

const history = { latency: [], jitter: [], loss: [], down: [], up: [], labels: [] };
let lastIssueKey = null;
let paused = false;

const $ = (id) => document.getElementById(id);

// ---------- metric cards ----------

const CARDS = [
    { id: 'latency', label: 'Latency (avg)', unit: 'ms' },
    { id: 'jitter', label: 'Jitter', unit: 'ms' },
    { id: 'loss', label: 'Packet loss', unit: '%' },
    { id: 'dns', label: 'DNS', unit: 'ms' },
    { id: 'tcp', label: 'TCP connect', unit: 'ms' },
    { id: 'http', label: 'HTTP TTFB', unit: 'ms' },
    { id: 'down', label: 'Download', unit: 'Mbps' },
    { id: 'up', label: 'Upload', unit: 'Mbps' },
];

function buildGrid() {
    const grid = $('metrics-grid');
    grid.innerHTML = CARDS.map(c => `
        <div class="metric-card">
            <div class="label">${c.label}</div>
            <div class="value status-dim" id="val-${c.id}">--</div>
            <div class="sub" id="sub-${c.id}"></div>
            <div class="bar"><div class="bar-fill" id="bar-${c.id}" style="width:0%"></div></div>
        </div>`).join('');
}

function setStatus(cls, text) {
    $('status-dot').className = 'dot ' + cls;
    $('status-text').textContent = text;
}

function colorForMs(v, warn) {
    if (v == null || v <= 0) return ['status-dim', ''];
    if (v > warn * 2.5) return ['status-red', 'bar-red'];
    if (v > warn) return ['status-yellow', 'bar-yellow'];
    return ['status-green', 'bar-green'];
}

function setCard(id, value, sub, colorCls, barCls, barPct) {
    const v = $('val-' + id);
    v.textContent = value;
    v.className = 'value ' + colorCls;
    $('sub-' + id).textContent = sub || '';
    const bar = $('bar-' + id);
    bar.className = 'bar-fill ' + (barCls || '');
    bar.style.width = Math.max(0, Math.min(100, barPct || 0)) + '%';
}

function renderReport(r) {
    const p = r.ping || {};
    const d = r.dns || {};
    const t = r.tcp || {};
    const h = r.http || {};
    const s = r.speed || {};

    // latency
    let [c, b] = colorForMs(p.avg_ms, 200);
    setCard('latency', p.avg_ms != null ? p.avg_ms.toFixed(1) : '--',
        p.received != null ? `${p.received}/${p.transmitted} probes · ${p.method || ''}` : '', c, b, (p.avg_ms || 0) / 5);

    // jitter
    [c, b] = colorForMs(p.jitter_ms, 50);
    setCard('jitter', p.jitter_ms != null ? p.jitter_ms.toFixed(1) : '--', '', c, b, (p.jitter_ms || 0) / 2);

    // loss
    const lossCls = (p.loss_pct || 0) >= 5 ? ['status-red', 'bar-red']
        : (p.loss_pct || 0) > 0 ? ['status-yellow', 'bar-yellow'] : ['status-green', 'bar-green'];
    setCard('loss', p.loss_pct != null ? p.loss_pct.toFixed(1) : '--', '', lossCls[0], lossCls[1], p.loss_pct || 0);

    // dns
    const dnsCls = d.ok ? ['status-green', 'bar-green'] : ['status-red', 'bar-red'];
    setCard('dns', d.ok ? (d.elapsed_ms || 0).toFixed(1) : 'FAIL',
        d.ok ? ((d.cached ? 'cached · ' : '') + (d.test_name ? `${d.test_name} lookup · ` : '') + (d.ips || []).join(', ')) : (d.error || ''),
        dnsCls[0], dnsCls[1], Math.min(100, (d.elapsed_ms || 0) / 10));

    // tcp
    const tcpCls = t.ok ? ['status-cyan', 'bar-cyan'] : ['status-red', 'bar-red'];
    setCard('tcp', t.ok ? (t.elapsed_ms || 0).toFixed(1) : 'FAIL', t.ok ? `port ${t.port}` : (t.error || ''),
        tcpCls[0], tcpCls[1], Math.min(100, (t.elapsed_ms || 0) / 5));

    // http
    let httpCls = ['status-dim', ''];
    if (h.ok) httpCls = h.status >= 500 ? ['status-red', 'bar-red']
        : h.status >= 400 ? ['status-yellow', 'bar-yellow'] : ['status-green', 'bar-green'];
    setCard('http', h.ok ? `${h.status}` : 'FAIL',
        h.ok ? `${h.status_text} · TTFB ${(h.ttfb_ms || 0).toFixed(0)}ms` : (h.error || ''),
        httpCls[0], httpCls[1], Math.min(100, (h.ttfb_ms || 0) / 10));

    // speed
    setCard('down', s.skipped ? 'skip' : (s.download_mbps || 0).toFixed(1), s.download_bytes ? fmtBytes(s.download_bytes) : '', 'status-cyan', 'bar-cyan', Math.min(100, (s.download_mbps || 0) / 10));
    setCard('up', s.skipped ? 'skip' : (s.upload_mbps || 0).toFixed(1), s.upload_bytes ? fmtBytes(s.upload_bytes) : '', 'status-green', 'bar-green', Math.min(100, (s.upload_mbps || 0) / 10));

    // status + banner
    const hasErr = (r.issues || []).some(i => i.level === 'error');
    const hasWarn = (r.issues || []).some(i => i.level === 'warning');
    if (hasErr) setStatus('dot-red', 'issues detected');
    else if (hasWarn) setStatus('dot-yellow', 'degraded');
    else setStatus('dot-green', 'healthy');

    renderBanner(r);
    $('network').textContent = networkLabel(r.network);
    $('run-info').textContent = `run ${r.timestamp} · total ${(r.run_ms / 1000).toFixed(1)}s`;
}

// { kind: 'ethernet', name: 'eth0' } -> "Ethernet (eth0)"
function networkLabel(n) {
    if (!n) return 'No connection found';
    const label = { wifi: 'Wi-Fi', ethernet: 'Ethernet', mobile: 'Mobile', vpn: 'VPN' }[n.kind] || 'Other';
    return !n.name || n.name.toLowerCase() === label.toLowerCase() ? label : `${label} (${n.name})`;
}

function renderBanner(r) {
    const banner = $('issue-banner');
    const issues = (r.issues || []).filter(i => i.level !== 'info');
    const key = issues.map(i => i.code + i.message).join('|');
    if (!issues.length) {
        banner.className = 'issue-banner hidden';
        banner.innerHTML = '';
        lastIssueKey = null;
        return;
    }
    const hasErr = issues.some(i => i.level === 'error');
    banner.className = 'issue-banner ' + (hasErr ? 'err' : 'warn');
    banner.innerHTML = '<strong>' + (hasErr ? 'Issues:' : 'Warnings:') + '</strong> ' +
        issues.map(i => escapeHtml(i.message)).join(' · ');
    if (key !== lastIssueKey) {
        addLog((hasErr ? '[!] ' : '[~] ') + r.issue_summary, hasErr);
        lastIssueKey = key;
    }
}

function fmtBytes(n) {
    if (n >= 1e6) return (n / 1e6).toFixed(1) + ' MB';
    if (n >= 1e3) return (n / 1e3).toFixed(0) + ' KB';
    return n + ' B';
}

function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

// ---------- charts (hand-rolled, no chart lib) ----------

function pushHistory(r) {
    history.labels.push(new Date().toLocaleTimeString());
    history.latency.push(r.ping?.avg_ms ?? null);
    history.jitter.push(r.ping?.jitter_ms ?? null);
    history.loss.push(r.ping?.loss_pct ?? null);
    history.down.push(r.speed?.skipped ? null : (r.speed?.download_mbps ?? null));
    history.up.push(r.speed?.skipped ? null : (r.speed?.upload_mbps ?? null));
    for (const k of Object.keys(history)) {
        if (history[k].length > MAX_POINTS) history[k].shift();
    }
}

function drawChart(canvasId, series, yLabel) {
    const canvas = $(canvasId);
    const dpr = window.devicePixelRatio || 1;
    const rect = canvas.getBoundingClientRect();
    if (rect.width === 0) return;
    canvas.width = rect.width * dpr;
    canvas.height = rect.height * dpr;
    const ctx = canvas.getContext('2d');
    ctx.scale(dpr, dpr);
    const W = rect.width, H = rect.height;
    const padL = 44, padB = 18, padT = 8, padR = 8;

    ctx.clearRect(0, 0, W, H);
    ctx.font = '10px monospace';

    const all = series.flatMap(s => s.data).filter(v => v != null);
    if (!all.length) {
        ctx.fillStyle = '#8b949e';
        ctx.fillText('no data yet', padL, H / 2);
        return;
    }
    const maxV = Math.max(...all, 1);
    const minV = Math.min(...all.filter(v => v > 0), 0);

    // gridlines + y labels
    ctx.strokeStyle = '#21262d';
    ctx.fillStyle = '#8b949e';
    ctx.textAlign = 'right';
    for (let i = 0; i <= 4; i++) {
        const y = padT + (H - padT - padB) * i / 4;
        ctx.beginPath(); ctx.moveTo(padL, y); ctx.lineTo(W - padR, y); ctx.stroke();
        const v = maxV - (maxV - minV) * i / 4;
        ctx.fillText(v >= 100 ? v.toFixed(0) : v.toFixed(1), padL - 6, y + 3);
    }
    ctx.textAlign = 'left';
    ctx.fillText(yLabel, padL, padT - 0 + 8 > H ? 8 : 8);

    const n = Math.max(...series.map(s => s.data.length), 1);
    for (const s of series) {
        ctx.strokeStyle = s.color;
        ctx.lineWidth = 1.6;
        ctx.beginPath();
        let started = false;
        s.data.forEach((v, i) => {
            if (v == null) { started = false; return; }
            const x = padL + (W - padL - padR) * (n === 1 ? 0.5 : i / (n - 1));
            const y = H - padB - (H - padT - padB) * ((v - minV) / (maxV - minV || 1));
            if (!started) { ctx.moveTo(x, y); started = true; }
            else ctx.lineTo(x, y);
        });
        ctx.stroke();
        // legend
        ctx.fillStyle = s.color;
    }
    // legends top-right
    let lx = W - padR;
    ctx.textAlign = 'right';
    for (const s of series.slice().reverse()) {
        const last = [...s.data].reverse().find(v => v != null);
        const label = `${s.name}${last != null ? ' ' + (last >= 100 ? last.toFixed(0) : last.toFixed(1)) : ''}`;
        ctx.fillStyle = s.color;
        ctx.fillText(label, lx, 12);
        lx -= ctx.measureText(label).width + 14;
    }
    ctx.textAlign = 'left';
}

function renderCharts() {
    drawChart('latency-chart', [
        { name: 'latency', color: '#58a6ff', data: history.latency },
        { name: 'jitter', color: '#d29922', data: history.jitter },
    ], 'ms');
    drawChart('speed-chart', [
        { name: 'down', color: '#39d2c0', data: history.down },
        { name: 'up', color: '#3fb950', data: history.up },
    ], 'Mbps');
}

// ---------- log ----------

function addLog(msg, isBad) {
    const box = $('log-content');
    if (box.querySelector('.dim')) box.innerHTML = '';
    const p = document.createElement('p');
    p.textContent = `[${new Date().toLocaleTimeString()}] ${msg}`;
    if (isBad) p.style.color = 'var(--red)';
    box.insertBefore(p, box.firstChild);
    while (box.children.length > 50) box.removeChild(box.lastChild);
}

// ---------- controls ----------

async function api(path, opts) {
    const r = await fetch(path, opts);
    if (!r.ok) throw new Error(`${path}: HTTP ${r.status}`);
    return r.json();
}

async function poll() {
    try {
        const r = await api('/api/report');
        renderReport(r);
        pushHistory(r);
        renderCharts();
    } catch (e) {
        setStatus('dot-gray', e.message.includes('503') ? 'first run in progress…' : e.message);
    }
}

async function loadHistory() {
    try {
        const items = await api('/api/history?n=' + MAX_POINTS);
        for (const r of items) {
            history.labels.push(r.timestamp?.slice(11, 19) || '');
            history.latency.push(r.ping?.avg_ms ?? null);
            history.jitter.push(r.ping?.jitter_ms ?? null);
            history.loss.push(r.ping?.loss_pct ?? null);
            history.down.push(r.speed?.skipped ? null : (r.speed?.download_mbps ?? null));
            history.up.push(r.speed?.skipped ? null : (r.speed?.upload_mbps ?? null));
        }
        renderCharts();
    } catch (_) { /* history empty yet — fine */ }
}

$('set-btn').addEventListener('click', async () => {
    const target = $('target').value.trim();
    if (!target) return;
    try {
        await api('/api/set-target', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ target }),
        });
        addLog('target set to ' + target);
        poll();
    } catch (e) { addLog('set-target failed: ' + e.message, true); }
});

$('target').addEventListener('keydown', e => { if (e.key === 'Enter') $('set-btn').click(); });

$('pause-btn').addEventListener('click', async () => {
    try {
        const r = await api('/api/toggle-pause', { method: 'POST', body: '' });
        paused = r.paused;
        $('pause-btn').textContent = paused ? 'Resume' : 'Pause';
        $('pause-btn').classList.toggle('paused', paused);
        addLog(paused ? 'monitoring paused' : 'monitoring resumed');
    } catch (e) { addLog('toggle-pause failed: ' + e.message, true); }
});

// ---------- boot ----------

buildGrid();
poll();
loadHistory();
setInterval(poll, POLL_MS);
window.addEventListener('resize', renderCharts);
addLog('dashboard loaded — polling /api/report every ' + POLL_MS / 1000 + 's');