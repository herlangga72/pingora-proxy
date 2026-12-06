export const STATIC_FALLBACK = '127.0.0.1:1';

export function blankRouteDraft() {
  return {
    host: '',
    description: '',
    addr: '',
    backends: '',
    lb_mode: 'round_robin',
    tls: false,
    sni: '',
    wireguard: false,
    protocol: 'auto',
    connect_timeout_ms: 5000,
    read_timeout_ms: 30000,
    write_timeout_ms: 30000,
    idle_timeout_secs: 60,
    tcp_keepalive: true,
    path_prefix: '',
    strip_prefix: false,
    request_headers: '{}',
    response_headers: '{}',
    max_body_size_mb: '',
    redirect_url: '',
    redirect_code: '',
    gzip: false,
    br: false,
    zstd: false,
    deflate: false,
    allowed_ips: '',
    blocked_ips: '',
    rate_limit_rps: '',
    static_root: ''
  };
}

export function routeMode(upstream) {
  return upstream?.static_root ? 'static' : 'proxy';
}

export function draftFromRoute(host, upstream) {
  const configured = new Set(upstream.compression || (upstream.gzip ? ['gzip'] : []));
  return {
    host,
    description: upstream.description || '',
    addr: upstream.addr || '',
    backends: (upstream.backends || []).join(', '),
    lb_mode: upstream.lb_mode || 'round_robin',
    tls: !!upstream.tls,
    sni: upstream.sni || '',
    wireguard: !!upstream.wireguard,
    protocol: upstream.protocol || 'auto',
    connect_timeout_ms: upstream.connect_timeout_ms ?? 5000,
    read_timeout_ms: upstream.read_timeout_ms ?? 30000,
    write_timeout_ms: upstream.write_timeout_ms ?? 30000,
    idle_timeout_secs: upstream.idle_timeout_secs ?? 60,
    tcp_keepalive: upstream.tcp_keepalive ?? true,
    path_prefix: upstream.path_prefix || '',
    strip_prefix: !!upstream.strip_prefix,
    request_headers: JSON.stringify(upstream.request_headers || {}, null, 2),
    response_headers: JSON.stringify(upstream.response_headers || {}, null, 2),
    max_body_size_mb: upstream.max_body_size_mb ?? '',
    redirect_url: upstream.redirect_url || '',
    redirect_code: upstream.redirect_code ?? '',
    gzip: configured.has('gzip') || !!upstream.gzip,
    br: configured.has('br') || configured.has('brotli'),
    zstd: configured.has('zstd'),
    deflate: configured.has('deflate'),
    allowed_ips: (upstream.allowed_ips || []).join(', '),
    blocked_ips: (upstream.blocked_ips || []).join(', '),
    rate_limit_rps: upstream.rate_limit_rps ?? '',
    static_root: upstream.static_root || ''
  };
}

export function splitList(value) {
  return (value || '')
    .split(/[\s,]+/)
    .map((v) => v.trim())
    .filter(Boolean);
}

export function parseMapJson(value, label) {
  if (!value.trim()) return {};
  try {
    const parsed = JSON.parse(value);
    if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw new Error('not an object');
    return Object.fromEntries(Object.entries(parsed).map(([k, v]) => [k, String(v)]));
  } catch {
    throw new Error(`${label} must be a JSON object`);
  }
}

export function validateDraft(draft, mode) {
  if (!draft.host.trim()) return 'Host is required';
  if (mode === 'static') {
    if (!draft.static_root.trim()) return 'Static directory is required';
    if (!draft.static_root.trim().startsWith('/')) return 'Static directory must be an absolute path';
  } else if (!draft.addr.trim()) {
    return 'Primary upstream is required';
  }
  return '';
}

export function buildUpstream(draft, mode) {
  const isStatic = mode === 'static';
  const num = (v, fallback) => {
    const n = Number(v);
    return Number.isFinite(n) ? n : fallback;
  };
  const optionalNum = (v) => (v === '' || v === null || v === undefined ? null : Number(v));

  return {
    description: draft.description.trim(),
    addr: isStatic ? draft.addr.trim() || STATIC_FALLBACK : draft.addr.trim(),
    backends: isStatic ? [] : splitList(draft.backends),
    lb_mode: draft.lb_mode,
    tls: isStatic ? false : draft.tls,
    sni: isStatic ? '' : draft.sni.trim(),
    connect_timeout_ms: num(draft.connect_timeout_ms, 5000),
    read_timeout_ms: num(draft.read_timeout_ms, 30000),
    write_timeout_ms: num(draft.write_timeout_ms, 30000),
    idle_timeout_secs: num(draft.idle_timeout_secs, 60),
    tcp_keepalive: draft.tcp_keepalive,
    wireguard: isStatic ? false : draft.wireguard,
    protocol: isStatic ? 'auto' : draft.protocol,
    path_prefix: draft.path_prefix.trim() || null,
    strip_prefix: draft.strip_prefix,
    request_headers: isStatic ? {} : parseMapJson(draft.request_headers, 'Request headers'),
    response_headers: parseMapJson(draft.response_headers, 'Response headers'),
    max_body_size_mb: optionalNum(draft.max_body_size_mb),
    redirect_url: isStatic ? null : draft.redirect_url.trim() || null,
    redirect_code: isStatic ? null : optionalNum(draft.redirect_code),
    gzip: draft.gzip,
    compression: [
      draft.gzip ? 'gzip' : '',
      draft.br ? 'br' : '',
      draft.zstd ? 'zstd' : '',
      draft.deflate ? 'deflate' : ''
    ].filter(Boolean),
    allowed_ips: splitList(draft.allowed_ips),
    blocked_ips: splitList(draft.blocked_ips),
    rate_limit_rps: optionalNum(draft.rate_limit_rps),
    static_root: isStatic ? draft.static_root.trim() : null
  };
}
