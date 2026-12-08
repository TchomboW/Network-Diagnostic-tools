#!/usr/bin/env python3
"""Network Diagnostic CLI — pure standard library, parallel checks.

The fast minimal checker: DNS resolves once, then ping / TCP / HTTPS+TTFB
run CONCURRENTLY (ThreadPoolExecutor) — no check waits behind another.
Ping uses raw ICMP when permitted and falls back to labeled TCP-connect
timing otherwise (never fake numbers). Reports loss%, min/avg/max, jitter,
TLS cert CN, HTTP TTFB.

Usage:
  network-diagnostic.py [target] [--count N] [--interval S] [--timeout S]
                        [--tcp-port P] [--json]

Exit codes: 0 = clean · 2 = issues detected · 1 = usage error
"""
import argparse
import concurrent.futures as cf
import http.client
import json
import socket
import ssl
import struct
import sys
import time

DEFAULT_TIMEOUT = 5.0
DEFAULT_COUNT = 4
DEFAULT_INTERVAL = 1.0
ICMP_ECHO_REPLY = 0


def normalize_target(t: str) -> str:
    """Accept IP, hostname, host:port, or URL; return the bare host.

    Parity with the Go engine's splitTarget: https://example.com/path and
    example.com:443 both diagnose example.com.
    """
    host = t
    if "://" in host:
        host = host.split("://", 1)[1]
        host = host.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
    if host.count(":") == 1 and not host.startswith("["):
        host = host.split(":", 1)[0]  # strip port (IPv6 literals start with '[')
    return host or t


def checksum(data: bytes) -> int:
    if len(data) % 2:
        data += b"\x00"
    total = 0
    for i in range(0, len(data), 2):
        total += (data[i] << 8) + data[i + 1]
    total = (total >> 16) + (total & 0xFFFF)
    total += total >> 16
    return ~total & 0xFFFF


def build_echo(ident: int, seq: int, size: int = 56) -> bytes:
    body = bytes([0x41 + (i % 26) for i in range(size)])
    hdr = struct.pack("!BBHHH", 8, 0, 0, ident, seq)
    chk = checksum(hdr + body)
    return struct.pack("!BBHHH", 8, 0, chk, ident, seq) + body


def parse_reply(data: bytes, ident: int, seq: int) -> bool:
    """Match an ICMP echo reply by id/seq; some platforms prepend IPv4 hdr."""
    for off in (0, 20):
        if len(data) >= off + 8:
            typ, _code, _chk, rid, rseq = struct.unpack("!BBHHH", data[off : off + 8])
            if typ == ICMP_ECHO_REPLY and rid == ident and rseq == seq:
                return True
    return False


def tcp_probe(ip: str, port: int, timeout: float):
    t0 = time.monotonic()
    try:
        with socket.create_connection((ip, port), timeout=timeout):
            return round((time.monotonic() - t0) * 1000, 2)
    except OSError:
        return None


def dns_check(host: str) -> dict:
    t0 = time.monotonic()
    try:
        infos = socket.getaddrinfo(host, 443, proto=socket.IPPROTO_TCP)
        elapsed = round((time.monotonic() - t0) * 1000, 2)
        ips = sorted({i[4][0] for i in infos})
        return {"ok": True, "ms": elapsed, "ips": ips[:8]}
    except OSError as e:
        return {"ok": False, "ms": round((time.monotonic() - t0) * 1000, 2),
                "error": str(e), "ips": []}


def open_raw_icmp():
    try:
        return socket.socket(socket.AF_INET, socket.SOCK_RAW,
                             socket.getprotobyname("icmp"))
    except (PermissionError, OSError):
        return None


def ping_check(ip: str, count: int, interval: float, timeout: float) -> dict:
    ident = 0x4E44  # "ND"
    sock = open_raw_icmp()
    mode = "icmp" if sock else "tcp-fallback"
    rtts = []
    try:
        for seq in range(1, count + 1):
            t0 = time.monotonic()
            rtt = None
            if sock:
                sent = True
                try:
                    sock.sendto(build_echo(ident, seq), (ip, 0))
                except OSError:
                    sent = False  # send failed → probe lost; don't wait for a reply
                if sent:
                    deadline = t0 + timeout
                    while time.monotonic() < deadline:
                        sock.settimeout(max(0.05, deadline - time.monotonic()))
                        try:
                            data, _ = sock.recvfrom(1024)
                        except (socket.timeout, OSError):
                            break  # timeout, or ICMP error (host/port unreachable)
                        if parse_reply(data, ident, seq):
                            rtt = (time.monotonic() - t0) * 1000
                            break
            else:
                rtt = tcp_probe(ip, 443, timeout)
            if rtt is not None:
                rtts.append(rtt)
            if seq < count:
                time.sleep(interval)
    finally:
        if sock:
            sock.close()
    loss = round(100.0 * (count - len(rtts)) / count, 1) if count else 100.0
    jitter = 0.0
    if len(rtts) > 1:
        jitter = sum(abs(rtts[i] - rtts[i - 1])
                     for i in range(1, len(rtts))) / (len(rtts) - 1)
    return {
        "mode": mode,
        "sent": count,
        "received": len(rtts),
        "loss_pct": loss,
        "min_ms": round(min(rtts), 2) if rtts else None,
        "avg_ms": round(sum(rtts) / len(rtts), 2) if rtts else None,
        "max_ms": round(max(rtts), 2) if rtts else None,
        "jitter_ms": round(jitter, 2) if rtts else None,
        "rtts_ms": [round(r, 2) for r in rtts],
    }


def https_check(host: str, timeout: float) -> dict:
    tls_cn = None
    ttfb = None
    status = None
    err = None
    try:
        ctx = ssl.create_default_context()
        with socket.create_connection((host, 443), timeout=timeout) as s:
            with ctx.wrap_socket(s, server_hostname=host) as ss:
                for rdn in ss.getpeercert().get("subject", ()):
                    for k, v in rdn:
                        if k == "commonName":
                            tls_cn = v
                            break
    except (OSError, ssl.SSLError) as e:
        err = f"tls: {e}"
    try:
        conn = http.client.HTTPSConnection(host, timeout=timeout)
        t0 = time.monotonic()
        conn.request("GET", "/")
        resp = conn.getresponse()
        ttfb = round((time.monotonic() - t0) * 1000, 2)
        status = resp.status
        resp.read(1)
        conn.close()
    except (OSError, http.client.HTTPException) as e:
        err = (f"{err}; " if err else "") + f"ttfb: {e}"
    return {"tls_cn": tls_cn, "ttfb_ms": ttfb, "status": status, "error": err}


def parse_args(argv):
    ap = argparse.ArgumentParser(
        description="Network Diagnostic Tool (parallel, stdlib-only)")
    ap.add_argument("target", nargs="?", default="google.com",
                    help="target host (default: google.com)")
    ap.add_argument("--count", type=int, default=DEFAULT_COUNT,
                    help=f"ping probes (default: {DEFAULT_COUNT})")
    ap.add_argument("--interval", type=float, default=DEFAULT_INTERVAL,
                    help=f"seconds between probes (default: {DEFAULT_INTERVAL})")
    ap.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT,
                    help=f"per-check timeout seconds (default: {DEFAULT_TIMEOUT})")
    ap.add_argument("--tcp-port", type=int, default=443,
                    help="TCP probe port (default: 443)")
    ap.add_argument("--json", action="store_true", help="emit JSON report")
    try:
        return ap.parse_args(argv)
    except SystemExit as e:  # remap argparse usage errors (2) to exit 1
        raise SystemExit(1 if e.code == 2 else e.code or 0)


def main(argv=None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])
    t_start = time.monotonic()

    host = normalize_target(args.target)  # URLs/host:port accepted; diagnose the host
    dns = dns_check(host)  # resolve once, then fan out in parallel
    ip = dns["ips"][0] if dns["ips"] else host
    with cf.ThreadPoolExecutor(max_workers=4) as ex:
        f_ping = ex.submit(ping_check, ip, args.count, args.interval, args.timeout)
        f_tcp = ex.submit(tcp_probe, ip, args.tcp_port, args.timeout)
        f_https = ex.submit(https_check, host, args.timeout)
        ping, tcp_ms, https = f_ping.result(), f_tcp.result(), f_https.result()

    issues = []
    if not dns["ok"]:
        issues.append("DNS resolution failed")
    if ping["received"] == 0:
        issues.append(f"ping 100% loss ({ping['mode']})")
    elif ping["loss_pct"] > 0:
        issues.append(f"ping {ping['loss_pct']}% loss")
    if tcp_ms is None:
        issues.append(f"TCP :{args.tcp_port} unreachable")
    if https["error"]:
        issues.append(f"HTTPS: {https['error']}")

    report = {
        "target": args.target,
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "wall_ms": round((time.monotonic() - t_start) * 1000, 1),
        "parallel": True,
        "dns": dns,
        "ping": ping,
        "tcp": {"port": args.tcp_port, "ms": tcp_ms, "ok": tcp_ms is not None},
        "https": https,
        "issues": issues,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(f"\nNetwork Diagnostics for: {args.target} "
              f"(checks ran in parallel, wall {report['wall_ms']:.0f} ms)")
        d = dns
        print(f"[DNS  ] {'OK' if d['ok'] else 'FAIL'} {d['ms']} ms -> "
              f"{', '.join(d['ips']) or d.get('error', '')}")
        p = ping
        if p["received"]:
            print(f"[PING ] {p['received']}/{p['sent']} probes, {p['loss_pct']}% loss"
                  f" | min {p['min_ms']} / avg {p['avg_ms']} / max {p['max_ms']} ms"
                  f" | jitter {p['jitter_ms']} ms ({p['mode']})")
        else:
            print(f"[PING ] 0/{p['sent']} probes replied ({p['mode']})")
        t = report["tcp"]
        print(f"[TCP  ] :{t['port']} {'OK in ' + str(t['ms']) + ' ms' if t['ok'] else 'FAILED'}")
        h = https
        tls = f"TLS CN={h['tls_cn']}" if h["tls_cn"] else "TLS"
        ttfb = f"TTFB {h['ttfb_ms']} ms" if h["ttfb_ms"] is not None else "TTFB n/a"
        code = f"HTTP {h['status']}" if h["status"] else ""
        err = f" — {h['error']}" if h["error"] else ""
        print(f"[HTTPS] {tls} | {ttfb} {code}{err}")
        print(f"[CHECK] {'no issues' if not issues else str(len(issues)) + ' issue(s): ' + '; '.join(issues)}")
    return 2 if issues else 0


if __name__ == "__main__":
    sys.exit(main())