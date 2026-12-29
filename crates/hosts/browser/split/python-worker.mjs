// Single-use classic Worker in the opaque execution realm.
// While idle as a standby, it holds NO workspace data, NO operation ID,
// NO credentials and NO pending requests. Discard after one invocation.
let python = null;
let started = false;
let running = false;
let httpWaiters = new Map();
let nextHttp = 0;
let tcpWaiters = new Map();
let nextTcp = 0;
const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: true });
const MAX_OUTPUT = 1024 * 1024;
const MAX_PY_ENV_ENTRY = 64 * 1024 * 1024;
const MAX_RESOLVED_PACKAGES = 64;
const DEFAULT_PYODIDE_BASE_URL = 'https://cdn.jsdelivr.net/pyodide/v0.29.3/full/';
const DEFAULT_PYPI_INDEX_URL = 'https://pypi.org/pypi';
const BUNDLED_PACKAGES = new Set(['numpy', 'packaging', 'micropip']);
const PURE_WHEEL_RE = /-(?:py3|py2\.py3|py3(?:[0-9]|1[0-3])|cp3(?:[0-9]|1[0-3]))-none-any\.whl$/;
const WASM_WHEEL_RE = /-(?:cp313-cp313|cp3(?:[2-9]|1[0-3])-abi3|(?:cp313|py3)-none)-pyodide_2025_0_wasm32\.whl$/;

function equal(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function normalizeCwd(input) {
  if (typeof input !== 'string' || !input || input.includes('\0') || input.includes('\\')) return '/workspace';
  const parts = input.split('/').filter(Boolean);
  const stack = [];
  for (const part of parts) {
    if (part === '.') continue;
    if (part === '..') stack.pop();
    else stack.push(part);
  }
  const normalized = '/' + stack.join('/');
  if (normalized === '/workspace' || normalized.startsWith('/workspace/')) return normalized;
  if (normalized === '/work' || normalized.startsWith('/work/')) return '/workspace' + normalized;
  return '/workspace';
}

function requestBrokerHttp(req, signal) {
  signal?.throwIfAborted();
  const id = String(++nextHttp);
  const abort = () => {
    if (!httpWaiters.delete(id)) return;
    self.postMessage({ type: 'http_cancel', id });
  };
  return new Promise((resolve, reject) => {
    const cancel = () => { abort(); reject(signal.reason); };
    signal?.addEventListener('abort', cancel, { once: true });
    httpWaiters.set(id, { resolve(reply) {
      signal?.removeEventListener('abort', cancel);
      resolve(reply);
    } });
    self.postMessage({ type: 'http_request', id, request: req });
  });
}

// Install only after an invocation owns this Worker. The runtime bootstrap
// and package restoration retain the pinned, network-free loader.
function requestBrokerTcp(type, payload) {
  const id = String(++nextTcp);
  return new Promise((resolve) => {
    tcpWaiters.set(id, { resolve });
    self.postMessage({ type, id, ...payload });
  });
}

function toUint8Copy(value) {
  if (value instanceof Uint8Array) return value;
  if (value && typeof value.getBuffer === 'function') {
    const buffer = value.getBuffer();
    try {
      return new Uint8Array(buffer.data);
    } finally {
      buffer.release();
    }
  }
  if (value && typeof value.toJs === 'function') {
    return new Uint8Array(value.toJs());
  }
  return new Uint8Array(value ?? []);
}

function installWispTcpBridge() {
  self.__mc_wisp_tcp = {
    open(host, port, tls, servername, insecure, timeoutMs) {
      return requestBrokerTcp('tcp_open', {
        request: {
          host: String(host),
          port: Number(port),
          tls: Boolean(tls),
          servername: servername ? String(servername) : undefined,
          insecure: Boolean(insecure),
          timeoutMs: timeoutMs == null ? undefined : Number(timeoutMs),
        },
      });
    },
    write(handle, data) {
      return requestBrokerTcp('tcp_write', {
        handle: Number(handle),
        data: toUint8Copy(data),
      });
    },
    read(handle, maxBytes, timeoutMs) {
      return requestBrokerTcp('tcp_read', {
        handle: Number(handle),
        max_bytes: Number(maxBytes),
        timeout_ms: timeoutMs == null ? undefined : Number(timeoutMs),
      });
    },
    close(handle) {
      return requestBrokerTcp('tcp_close', { handle: Number(handle) });
    },
    shutdownWrite(handle) {
      return requestBrokerTcp('tcp_shutdown_write', { handle: Number(handle) });
    },
    peek(handle) {
      return requestBrokerTcp('tcp_peek', { handle: Number(handle) });
    },
  };
}

const WISP_SOCKET_SHIM = `
import enum as _enum
import io as _io
import sys as _sys
import types as _types
import errno as _errno
import socket as _socket
import select as _select
import selectors as _selectors
import js as _js
from pyodide.ffi import can_run_sync as _can_run_sync, run_sync as _run_sync

if not getattr(_socket, "_mc_wisp_patched", False):
    _bridge = _js.__mc_wisp_tcp
    _orig_select = _select.select
    _orig_poll = getattr(_select, "poll", None)
    _next_fd = [1000]
    _fd_map = {}

    def _alloc_fd():
        fd = _next_fd[0]
        _next_fd[0] += 1
        return fd

    def _js_call(promise, is_tls=False):
        if not _can_run_sync():
            raise OSError(_errno.ENOSYS, "JSPI run_sync is unavailable in this browser")
        res = _run_sync(promise)
        if hasattr(res, "ok") and not res.ok:
            msg = str(getattr(res, "error", "Wisp TCP operation failed"))
            code = getattr(res, "code", None)
            if code == "timeout":
                raise _socket.timeout(msg)
            if code == "again":
                raise BlockingIOError(_errno.EAGAIN, msg)
            low = msg.lower()
            if is_tls:
                if any(tok in low for tok in ("cert", "certificate", "x509", "hostname", "issuer", "expired", "self-signed", "self signed", "untrusted", "verify")):
                    raise _ssl_mod.SSLCertVerificationError(msg)
                raise _ssl_mod.SSLError(msg)
            raise OSError(_errno.ECONNREFUSED if "refused" in low else _errno.EIO, msg)
        return res

    def _extract_bytes(val):
        if val is None:
            return b""
        if hasattr(val, "to_bytes"):
            return val.to_bytes()
        if hasattr(val, "to_py"):
            return bytes(val.to_py())
        return bytes(val)

    class _WispSocketIO(_io.RawIOBase):
        def __init__(self, sock, mode):
            self._sock = sock
            self._mode = mode
            self._closed = False
        def readable(self):
            return "r" in self._mode
        def writable(self):
            return "w" in self._mode
        def readinto(self, b):
            if self._closed:
                return 0
            view = memoryview(b).cast("B")
            if len(view) == 0:
                return 0
            try:
                data = self._sock._recv_raw(len(view))
            except BlockingIOError:
                return None
            n = len(data)
            view[:n] = data
            return n
        def write(self, b):
            if self._closed:
                raise ValueError("I/O operation on closed socket")
            view = memoryview(b).cast("B")
            self._sock._sendall_raw(view)
            return len(view)
        def close(self):
            if not self._closed:
                self._closed = True
                super().close()
                self._sock._decref_io()

    class _WispSocket:
        def __init__(self, family=_socket.AF_INET, type=_socket.SOCK_STREAM, proto=0, fileno=None):
            if (type & ~(getattr(_socket, "SOCK_CLOEXEC", 0) | getattr(_socket, "SOCK_NONBLOCK", 0))) != _socket.SOCK_STREAM:
                raise OSError(_errno.EPROTONOSUPPORT, "Wisp socket supports SOCK_STREAM only")
            self.family = family
            self.type = _socket.SOCK_STREAM
            self.proto = proto or getattr(_socket, "IPPROTO_TCP", 6)
            self._handle = None
            self._fd = _alloc_fd()
            _fd_map[self._fd] = self
            self._timeout = _socket.getdefaulttimeout()
            self._peer = None
            self._closed = False
            self._io_refs = 0
            self._bytes_transferred = 0
            self._tls_ctx = None
            self._tls_servername = None
            self._tls_active = False

        def fileno(self):
            return -1 if self._closed else self._fd

        def settimeout(self, value):
            if value is not None and value < 0:
                raise ValueError("Timeout value out of range")
            self._timeout = value

        def gettimeout(self):
            return self._timeout

        def setblocking(self, flag):
            self._timeout = None if flag else 0.0

        def setsockopt(self, level, optname, value, optlen=None):
            pass

        def getsockopt(self, level, optname, buflen=None):
            return 0

        def getpeername(self):
            if self._peer is None:
                raise OSError(_errno.ENOTCONN, "Socket is not connected")
            return self._peer

        def getsockname(self):
            return ("0.0.0.0", 0)

        def _timeout_ms(self):
            if self._timeout is None:
                return None
            if self._timeout == 0:
                return 0
            return max(1, int(self._timeout * 1000))

        def _open_remote(self, host, port, tls=False, servername=None, insecure=False):
            res = _js_call(_bridge.open(str(host), int(port), bool(tls), servername, bool(insecure), self._timeout_ms()), is_tls=bool(tls))
            self._handle = int(res.handle)
            self._peer = (str(host), int(port))
            self._tls_active = bool(tls)

        def connect(self, address):
            if self._closed:
                raise OSError(_errno.EBADF, "Bad file descriptor")
            if self._handle is not None:
                self._close_handle(release_fd=False)
            host, port = address[0], int(address[1])
            if isinstance(host, (bytes, bytearray)):
                host = host.decode("utf-8")
            if self._tls_ctx is not None:
                insecure = (self._tls_ctx.verify_mode == 0)
                sni = self._tls_servername or host
                self._open_remote(host, port, tls=True, servername=sni, insecure=insecure)
            else:
                self._open_remote(host, port, tls=False)

        def connect_ex(self, address):
            try:
                self.connect(address)
                return 0
            except OSError as exc:
                return exc.errno or _errno.ECONNREFUSED

        def _sendall_raw(self, data):
            if self._handle is None:
                raise OSError(_errno.ENOTCONN, "Socket is not connected")
            raw = bytes(data)
            if not raw:
                return
            chunk_size = 524288
            for off in range(0, len(raw), chunk_size):
                chunk = raw[off:off + chunk_size]
                _js_call(_bridge.write(self._handle, chunk))
                self._bytes_transferred += len(chunk)

        def sendall(self, data, flags=0):
            if self._closed or self._handle is None:
                raise OSError(_errno.ENOTCONN, "Socket is not connected")
            self._sendall_raw(data)

        def send(self, data, flags=0):
            raw = bytes(data)
            self.sendall(raw, flags)
            return len(raw)

        def _recv_raw(self, bufsize):
            if self._handle is None:
                return b""
            n = int(bufsize)
            if n < 0:
                raise ValueError("negative buffersize in recv")
            if n == 0:
                return b""
            n = min(n, 1048576)
            res = _js_call(_bridge.read(self._handle, n, self._timeout_ms()))
            data = _extract_bytes(res.data)
            if data:
                self._bytes_transferred += len(data)
            return data

        def recv(self, bufsize, flags=0):
            if self._closed or self._handle is None:
                return b""
            return self._recv_raw(bufsize)

        def recv_into(self, buffer, nbytes=0, flags=0):
            view = memoryview(buffer).cast("B")
            if nbytes is None:
                nbytes = 0
            nbytes = int(nbytes)
            if nbytes < 0:
                raise ValueError("negative buffersize in recv_into")
            want = len(view) if nbytes == 0 else min(nbytes, len(view))
            if want == 0:
                return 0
            data = self.recv(want, flags)
            n = len(data)
            view[:n] = data
            return n

        def makefile(self, mode="r", buffering=None, *, encoding=None, errors=None, newline=None):
            if not set(mode) <= {"r", "w", "b"}:
                raise ValueError(f"invalid mode {mode!r}")
            writing = "w" in mode
            reading = "r" in mode or not writing
            binary = "b" in mode
            self._io_refs += 1
            raw = _WispSocketIO(self, ("r" if reading else "") + ("w" if writing else ""))
            bufsize = _io.DEFAULT_BUFFER_SIZE if buffering is None or buffering < 0 else buffering
            if bufsize == 0:
                return raw
            if reading and writing:
                stream = _io.BufferedRWPair(raw, raw, bufsize)
            elif reading:
                stream = _io.BufferedReader(raw, bufsize)
            else:
                stream = _io.BufferedWriter(raw, bufsize)
            if binary:
                return stream
            return _io.TextIOWrapper(stream, encoding=encoding, errors=errors, newline=newline)

        def _decref_io(self):
            self._io_refs = max(0, self._io_refs - 1)
            if self._io_refs == 0 and self._closed:
                self._close_handle()

        def _close_handle(self, release_fd=True):
            handle = self._handle
            self._handle = None
            if release_fd:
                _fd_map.pop(self._fd, None)
            if handle is not None:
                try:
                    _run_sync(_bridge.close(handle))
                except Exception:
                    pass

        def shutdown(self, how):
            shut_rd = getattr(_socket, "SHUT_RD", 0)
            shut_wr = getattr(_socket, "SHUT_WR", 1)
            if how == shut_rd:
                return
            if how == shut_wr:
                if self._handle is not None:
                    try:
                        _run_sync(_bridge.shutdownWrite(self._handle))
                    except Exception:
                        pass
                return
            self._close_handle()

        def close(self):
            if not self._closed:
                self._closed = True
                if self._io_refs == 0:
                    self._close_handle()

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            self.close()

    def _wisp_getaddrinfo(host, port, family=0, type=0, proto=0, flags=0):
        if host is None:
            host = "127.0.0.1"
        elif isinstance(host, (bytes, bytearray)):
            host = host.decode("utf-8")
        if isinstance(port, (bytes, bytearray)):
            port = port.decode("utf-8")
        if isinstance(port, int):
            p = port
        elif isinstance(port, str) and port.isdigit():
            p = int(port)
        elif port in (None, ""):
            p = 0
        elif port == "http":
            p = 80
        elif port == "https":
            p = 443
        else:
            try:
                p = _socket.getservbyname(str(port))
            except Exception:
                p = int(port)
        return [(_socket.AF_INET, _socket.SOCK_STREAM, 6, "", (str(host), p))]

    def _wisp_gethostbyname(host):
        if isinstance(host, (bytes, bytearray)):
            return host.decode("utf-8")
        return str(host)

    def _wisp_create_connection(address, timeout=_socket._GLOBAL_DEFAULT_TIMEOUT, source_address=None, **kwargs):
        host, port = address
        sock = _WispSocket(_socket.AF_INET, _socket.SOCK_STREAM)
        if timeout is not _socket._GLOBAL_DEFAULT_TIMEOUT:
            sock.settimeout(timeout)
        try:
            sock.connect((host, port))
        except Exception:
            sock.close()
            raise
        return sock

    def _resolve_wisp_socket(item):
        if isinstance(item, _WispSocket):
            return item
        if isinstance(item, int):
            return _fd_map.get(item)
        fn = getattr(item, "fileno", None)
        if callable(fn):
            try:
                return _fd_map.get(fn())
            except Exception:
                return None
        return None

    def _wisp_readable(sock, timeout):
        if sock._closed or sock._handle is None:
            return True
        if timeout == 0:
            try:
                res = _run_sync(_bridge.peek(sock._handle))
                return bool(getattr(res, "readable", False))
            except Exception:
                return True
        return True

    def _wisp_select(rlist, wlist, xlist, timeout=None):
        has_wisp = (
            any(_resolve_wisp_socket(x) is not None for x in rlist)
            or any(_resolve_wisp_socket(x) is not None for x in wlist)
            or any(_resolve_wisp_socket(x) is not None for x in xlist)
        )
        if has_wisp:
            rr = []
            for x in rlist:
                ws = _resolve_wisp_socket(x)
                if ws is not None and _wisp_readable(ws, timeout):
                    rr.append(x)
            ww = []
            for x in wlist:
                ws = _resolve_wisp_socket(x)
                if ws is not None and not ws._closed:
                    ww.append(x)
            return rr, ww, []
        return _orig_select(rlist, wlist, xlist, timeout)

    class _WispPoll:
        def __init__(self):
            self._wisp = {}
            self._native = _orig_poll() if _orig_poll is not None else None
        def register(self, fd, eventmask=0):
            ws = _resolve_wisp_socket(fd)
            if ws is not None:
                self._wisp[ws._fd] = (ws, eventmask or 0x005)
            elif self._native is not None:
                self._native.register(fd, eventmask)
        def modify(self, fd, eventmask):
            ws = _resolve_wisp_socket(fd)
            if ws is not None:
                self._wisp[ws._fd] = (ws, eventmask)
            elif self._native is not None:
                self._native.modify(fd, eventmask)
        def unregister(self, fd):
            key = fd if isinstance(fd, int) else getattr(fd, "fileno", lambda: -1)()
            if key in self._wisp:
                self._wisp.pop(key, None)
            elif self._native is not None:
                self._native.unregister(fd)
        def poll(self, timeout=None):
            if self._wisp:
                out = []
                pollin = getattr(_select, "POLLIN", 0x001)
                pollout = getattr(_select, "POLLOUT", 0x004)
                for fd, (ws, mask) in list(self._wisp.items()):
                    revents = 0
                    if (mask & pollin) and _wisp_readable(ws, timeout):
                        revents |= pollin
                    if (mask & pollout) and not ws._closed:
                        revents |= pollout
                    if revents:
                        out.append((fd, revents))
                return out
            if self._native is not None:
                return self._native.poll(timeout)
            return []

    _socket.socket = _WispSocket
    _socket.SocketType = _WispSocket
    _socket.getaddrinfo = _wisp_getaddrinfo
    _socket.gethostbyname = _wisp_gethostbyname
    _socket.create_connection = _wisp_create_connection
    _socket._mc_wisp_patched = True
    _select.select = _wisp_select
    if hasattr(_select, "poll"):
        _select.poll = _WispPoll
    if hasattr(_selectors, "SelectSelector"):
        _selectors.SelectSelector._select = staticmethod(_wisp_select)
    if hasattr(_selectors, "PollSelector"):
        _selectors.PollSelector._selector_cls = _WispPoll

    # Minimal ssl module backed by Epoxy-TLS over Wisp
    _ssl_mod = _types.ModuleType("ssl")
    class SSLError(OSError): pass
    class SSLCertVerificationError(SSLError): pass
    class SSLWantReadError(SSLError): pass
    class SSLWantWriteError(SSLError): pass
    class SSLZeroReturnError(SSLError): pass
    class SSLEOFError(SSLError): pass
    class CertificateError(ValueError): pass
    class _Purpose:
        SERVER_AUTH = "SERVER_AUTH"
        CLIENT_AUTH = "CLIENT_AUTH"

    class VerifyMode(_enum.IntEnum):
        CERT_NONE = 0
        CERT_OPTIONAL = 1
        CERT_REQUIRED = 2

    class VerifyFlags(_enum.IntFlag):
        VERIFY_DEFAULT = 0
        VERIFY_CRL_CHECK_LEAF = 0x4
        VERIFY_CRL_CHECK_CHAIN = 0xC
        VERIFY_X509_STRICT = 0x20
        VERIFY_X509_TRUSTED_FIRST = 0x8000
        VERIFY_X509_PARTIAL_CHAIN = 0x80000

    class Options(_enum.IntFlag):
        OP_ALL = 0x80000050
        OP_NO_SSLv2 = 0x01000000
        OP_NO_SSLv3 = 0x02000000
        OP_NO_TLSv1 = 0x04000000
        OP_NO_TLSv1_1 = 0x10000000
        OP_NO_TLSv1_2 = 0x08000000
        OP_NO_TLSv1_3 = 0x20000000
        OP_NO_COMPRESSION = 0x00020000
        OP_NO_TICKET = 0x00004000
        OP_SINGLE_DH_USE = 0x00100000
        OP_SINGLE_ECDH_USE = 0x00080000

    class TLSVersion(_enum.IntEnum):
        MINIMUM_SUPPORTED = -2
        SSLv3 = 0x0300
        TLSv1 = 0x0301
        TLSv1_1 = 0x0302
        TLSv1_2 = 0x0303
        TLSv1_3 = 0x0304
        MAXIMUM_SUPPORTED = -1

    class SSLSocket(_WispSocket):
        def __init__(self, sock, context, server_hostname=None, do_handshake_on_connect=True):
            super().__init__(sock.family, sock.type, sock.proto)
            self._timeout = sock._timeout
            self._tls_ctx = context
            self._tls_servername = server_hostname
            self._peer = sock._peer
            self._handle = sock._handle
            self._bytes_transferred = sock._bytes_transferred
            self._tls_active = False
            sock._handle = None
            sock._closed = True
            _fd_map.pop(sock._fd, None)
            if self._handle is not None and do_handshake_on_connect:
                try:
                    self.do_handshake()
                except Exception:
                    self._close_handle()
                    raise

        @property
        def context(self):
            return self._tls_ctx

        @property
        def server_hostname(self):
            return self._tls_servername

        def pending(self):
            return 0

        def read(self, length=1024, buffer=None):
            if buffer is not None:
                return self.recv_into(buffer, length)
            return self.recv(length)

        def write(self, data):
            return self.send(data)

        def do_handshake(self, block=False):
            if self._tls_active:
                return
            if self._bytes_transferred > 0:
                raise SSLError("In-place STARTTLS after data transfer is not supported over Wisp TCP")
            if self._peer is None:
                raise SSLError("SSL handshake requires a connected peer")
            old = self._handle
            self._handle = None
            if old is not None:
                try:
                    _run_sync(_bridge.close(old))
                except Exception:
                    pass
            host, port = self._peer
            insecure = (self._tls_ctx.verify_mode == 0)
            sni = self._tls_servername or host
            self._open_remote(host, port, tls=True, servername=sni, insecure=insecure)

        def getpeercert(self, binary_form=False):
            return b"" if binary_form else {}

        def version(self):
            return "TLSv1.3"

        def cipher(self):
            return ("Epoxy-TLS", "TLSv1.3", 256)

        def selected_alpn_protocol(self):
            return None

        def unwrap(self):
            self.close()
            return self

    class SSLContext:
        def __init__(self, protocol=2):
            self.protocol = protocol
            self.verify_mode = VerifyMode.CERT_REQUIRED
            self.check_hostname = True
            self.hostname_checks_common_name = False
            self.options = int(Options.OP_ALL)
            self.minimum_version = TLSVersion.MINIMUM_SUPPORTED
            self.maximum_version = TLSVersion.MAXIMUM_SUPPORTED
            self.verify_flags = VerifyFlags.VERIFY_DEFAULT
            self.post_handshake_auth = False
        def load_default_certs(self, purpose=_Purpose.SERVER_AUTH): pass
        def load_verify_locations(self, cafile=None, capath=None, cadata=None): pass
        def set_default_verify_paths(self): pass
        def set_alpn_protocols(self, alpn_protocols): pass
        def set_ciphers(self, cipherlist): pass
        def load_cert_chain(self, certfile, keyfile=None, password=None): pass
        def get_ca_certs(self, binary_form=False): return []
        def wrap_socket(self, sock, server_side=False, do_handshake_on_connect=True, suppress_ragged_eofs=True, server_hostname=None, session=None):
            if server_side:
                raise SSLError("Server-side TLS is unavailable in browser Wisp sandbox")
            return SSLSocket(sock, self, server_hostname=server_hostname, do_handshake_on_connect=do_handshake_on_connect)

    def _create_default_context(purpose=_Purpose.SERVER_AUTH, *, cafile=None, capath=None, cadata=None):
        ctx = SSLContext(16)
        ctx.verify_mode = VerifyMode.CERT_REQUIRED
        ctx.check_hostname = True
        return ctx

    def _create_unverified_context(*args, **kwargs):
        ctx = SSLContext(16)
        ctx.check_hostname = False
        ctx.verify_mode = VerifyMode.CERT_NONE
        return ctx

    _ssl_mod.SSLError = SSLError
    _ssl_mod.SSLCertVerificationError = SSLCertVerificationError
    _ssl_mod.SSLWantReadError = SSLWantReadError
    _ssl_mod.SSLWantWriteError = SSLWantWriteError
    _ssl_mod.SSLZeroReturnError = SSLZeroReturnError
    _ssl_mod.SSLEOFError = SSLEOFError
    _ssl_mod.CertificateError = CertificateError
    _ssl_mod.Purpose = _Purpose
    _ssl_mod.VerifyMode = VerifyMode
    _ssl_mod.VerifyFlags = VerifyFlags
    _ssl_mod.Options = Options
    _ssl_mod.TLSVersion = TLSVersion
    for _enum_cls in (VerifyMode, VerifyFlags, Options):
        for _member in _enum_cls:
            setattr(_ssl_mod, _member.name, _member)
    _ssl_mod.PROTOCOL_TLS = 2
    _ssl_mod.PROTOCOL_TLS_CLIENT = 16
    _ssl_mod.PROTOCOL_TLS_SERVER = 17
    _ssl_mod.PROTOCOL_SSLv23 = 2
    _ssl_mod.HAS_SNI = True
    _ssl_mod.HAS_ALPN = False
    _ssl_mod.HAS_ECDH = True
    _ssl_mod.HAS_TLSv1_2 = True
    _ssl_mod.HAS_TLSv1_3 = True
    _ssl_mod.HAS_NEVER_CHECK_COMMON_NAME = False
    _ssl_mod.OPENSSL_VERSION = "Epoxy-TLS (Wisp)"
    _ssl_mod.OPENSSL_VERSION_INFO = (3, 0, 0, 0, 0)
    _ssl_mod.OPENSSL_VERSION_NUMBER = 0x30000000
    _ssl_mod.SSLContext = SSLContext
    _ssl_mod.SSLSocket = SSLSocket
    _ssl_mod.create_default_context = _create_default_context
    _ssl_mod._create_default_https_context = _create_default_context
    _ssl_mod._create_unverified_context = _create_unverified_context
    _sys.modules["ssl"] = _ssl_mod

    # Patch http.client.HTTPSConnection.connect so urllib.request/http.client opens one TLS tunnel directly.
    import http.client as _hc
    def _wisp_https_connect(self):
        if self._tunnel_host:
            raise _ssl_mod.SSLError("HTTP CONNECT tunneling is not supported in browser Wisp HTTPSConnection")
        raw = _WispSocket(_socket.AF_INET, _socket.SOCK_STREAM)
        if self.timeout is not _socket._GLOBAL_DEFAULT_TIMEOUT:
            raw.settimeout(self.timeout)
        wrapped = self._context.wrap_socket(raw, server_hostname=self.host, do_handshake_on_connect=False)
        wrapped.connect((self.host, self.port))
        self.sock = wrapped
    _hc.HTTPSConnection.connect = _wisp_https_connect
`;

async function invocationFetch(input, init) {
  const request = new Request(input, init);
  const headers = init?.headers
    ? init.headers instanceof Headers
      ? [...init.headers]
      : Array.isArray(init.headers)
        ? init.headers.map(([k, v]) => [String(k), String(v)])
        : Object.entries(init.headers).map(([k, v]) => [String(k), String(v)])
    : [...request.headers];
  const body = request.body ? new Uint8Array(await request.arrayBuffer()) : null;
  const reply = await requestBrokerHttp({
    method: request.method,
    url: request.url,
    headers,
    body,
    mode: request.mode,
    integrity: request.integrity,
    cache: request.cache,
    follow_redirects: request.redirect !== 'error',
  }, request.signal);
  if (reply.error) throw Error(reply.error);
  const response = new Response(reply.body, {
    status: reply.status, statusText: reply.statusText, headers: reply.headers,
  });
  Object.defineProperty(response, 'url', { value: reply.url ?? request.url });
  return response;
}

function ensureDir(FS, path) {
  const parts = path.split('/').filter(Boolean);
  let cur = '';
  for (const part of parts) {
    cur += '/' + part;
    try { FS.stat(cur); } catch { FS.mkdir(cur); }
  }
}

function snapshotWorkspace(FS) {
  const entries = new Map();
  const walk = dir => {
    let names;
    try { names = FS.readdir(dir); } catch { return; }
    for (const name of names) {
      if (name === '.' || name === '..') continue;
      const full = dir === '/' ? '/' + name : dir + '/' + name;
      let stat;
      try { stat = FS.lstat(full); } catch { continue; }
      if (FS.isDir(stat.mode)) {
        entries.set(full, { kind: 'directory', data: new Uint8Array() });
        walk(full);
      } else if (FS.isFile(stat.mode)) {
        entries.set(full, { kind: 'file', data: new Uint8Array(FS.readFile(full)) });
      }
    }
  };
  walk('/workspace');
  return entries;
}

function computeChanges(before, after) {
  const changes = [];
  for (const [path, entry] of after) {
    const prev = before.get(path);
    if (!prev || prev.kind !== entry.kind || (entry.kind === 'file' && !equal(prev.data, entry.data))) {
      changes.push({ path, kind: entry.kind, data: entry.data });
    }
  }
  for (const [path, prev] of before) {
    if (!after.has(path)) {
      changes.push({ path, kind: prev.kind, remove: true, data: new Uint8Array() });
    }
  }
  return changes;
}

function normalizePkgName(name) {
  return String(name ?? '').trim().toLowerCase().replace(/[-_.]+/g, '-');
}

function isCompatibleWheel(filename) {
  if (typeof filename !== 'string' || !filename.endsWith('.whl') || filename.includes('/') || filename.includes('\\')) return false;
  return PURE_WHEEL_RE.test(filename) || WASM_WHEEL_RE.test(filename);
}

function isSafeArchiveName(filename, ext) {
  if (typeof filename !== 'string' || !filename.length || filename.length > 255) return false;
  if (filename.includes('/') || filename.includes('\\') || filename.includes('..')) return false;
  if (ext === '.zip') return /^[a-zA-Z0-9_][a-zA-Z0-9_.+!-]*\.zip$/.test(filename);
  return isCompatibleWheel(filename);
}

function parseWheelIdentity(filename) {
  const base = filename.replace(/\.whl$/, '');
  const parts = base.split('-');
  if (parts.length < 5) return null;
  const name = normalizePkgName(parts[0]);
  const version = parts[1];
  const abi = parts.slice(2).join('-');
  return { name, version, abi };
}

function resolveRepoConfig(raw) {
  const pyodideRaw = typeof raw?.pyodideBaseUrl === 'string' && raw.pyodideBaseUrl.trim()
    ? raw.pyodideBaseUrl.trim()
    : DEFAULT_PYODIDE_BASE_URL;
  const pypiRaw = typeof raw?.pypiIndexUrl === 'string' && raw.pypiIndexUrl.trim()
    ? raw.pypiIndexUrl.trim()
    : DEFAULT_PYPI_INDEX_URL;
  const lockfileUrl = typeof raw?.lockfileUrl === 'string' && raw.lockfileUrl.trim()
    ? raw.lockfileUrl.trim()
    : null;
  return {
    pyodideBaseUrl: pyodideRaw.endsWith('/') ? pyodideRaw : pyodideRaw + '/',
    lockfileUrl,
    pypiIndexUrl: pypiRaw.replace(/\/+$/, ''),
  };
}

function runPyWithGlobals(vars, code) {
  const keys = Object.keys(vars);
  for (const k of keys) python.globals.set(k, vars[k]);
  try {
    return python.runPython(code);
  } finally {
    for (const k of keys) {
      try { if (python.globals.has?.(k)) python.globals.delete?.(k); } catch {}
    }
  }
}

async function fetchBrokerBytes(url, headers, wispActive, label) {
  const reply = await requestBrokerHttp({
    method: 'GET',
    url,
    headers,
    follow_redirects: Boolean(wispActive),
    body: null,
  });
  if (reply.error || reply.status !== 200 || !(reply.body instanceof Uint8Array)) {
    throw Error(`failed to fetch ${label}: ${reply.error || 'HTTP ' + reply.status}`);
  }
  return reply;
}

function syncMicropipCompat(syncLockfile) {
  runPyWithGlobals({ __mc_sync_lock: Boolean(syncLockfile) }, `
import sys as _sys
if "micropip._compat._compat_in_pyodide" in _sys.modules:
    import pyodide_js as _pj
    _mod = _sys.modules["micropip._compat._compat_in_pyodide"]
    _cls = getattr(_mod, "CompatibilityInPyodide", None)
    if _cls is not None:
        _cls.loadPackage = _pj.loadPackage
        _cls.lockfile_base_url = _pj.lockfileBaseUrl
    if __mc_sync_lock:
        _pkgs = _pj._api.lockfile_packages.to_py()
        _info = _pj._api.lockfile_info.to_py()
        if hasattr(_mod, "LOCKFILE_PACKAGES"):
            _mod.LOCKFILE_PACKAGES = _pkgs
        if hasattr(_mod, "LOCKFILE_INFO"):
            _mod.LOCKFILE_INFO = _info
        if _cls is not None:
            _cls.lockfile_packages = _pkgs
            _cls.lockfile_info = _info
`);
}

function installLockfileObject(lock) {
  python._api.lockfile = lock;
  python._api.lockfile_info = lock.info;
  python._api.lockfile_packages = lock.packages;
  python._api.lockfile_unvendored_stdlibs_and_test = [];
  const importMap = new Map();
  for (const [key, entry] of Object.entries(lock.packages ?? {})) {
    for (const imp of entry?.imports ?? []) {
      importMap.set(imp, key);
    }
  }
  python._api._import_name_to_package_name = importMap;
  syncMicropipCompat(true);
}

function applyRepoConfig(repoConfig, wispActive) {
  if (python?._api?.config) {
    python._api.config.packageBaseUrl = repoConfig.pyodideBaseUrl;
    python._api.config.packageCacheDir = repoConfig.pyodideBaseUrl;
    python._api.config.cdnUrl = repoConfig.pyodideBaseUrl;
  }
  if (python?._api?.packageManager) {
    python._api.packageManager.installBaseUrl = repoConfig.pyodideBaseUrl;
    if ('cdnURL' in python._api.packageManager) {
      python._api.packageManager.cdnURL = repoConfig.pyodideBaseUrl;
    }
  }
  let ensureCustomLockfile = null;
  if (repoConfig.lockfileUrl) {
    let lockfileSyncPromise = null;
    ensureCustomLockfile = () => {
      if (!lockfileSyncPromise) {
        lockfileSyncPromise = fetchLockfileRaw(repoConfig, wispActive)
          .then(lock => {
            installLockfileObject(lock);
          })
          .catch(err => {
            lockfileSyncPromise = null;
            throw err;
          });
      }
      return lockfileSyncPromise;
    };
    // Wrap before importing micropip so CompatibilityInPyodide snapshots the wrapped loader.
    const origLoadPackage = python.loadPackage;
    python.loadPackage = async (...args) => {
      await ensureCustomLockfile();
      return origLoadPackage(...args);
    };
    if (typeof python.loadPackagesFromImports === 'function') {
      const origFromImports = python.loadPackagesFromImports;
      python.loadPackagesFromImports = async (...args) => {
        await ensureCustomLockfile();
        return origFromImports(...args);
      };
    }
    if (python._api?.packageManager?.loadPackage) {
      const origPmLoad = python._api.packageManager.loadPackage.bind(python._api.packageManager);
      python._api.packageManager.loadPackage = async (...args) => {
        await ensureCustomLockfile();
        return origPmLoad(...args);
      };
    }
    self.__mc_ensure_lockfile = ensureCustomLockfile;
  }
  const customIndex = repoConfig.pypiIndexUrl !== DEFAULT_PYPI_INDEX_URL;
  if (customIndex || ensureCustomLockfile) {
    const micropip = python.pyimport('micropip');
    try {
      if (customIndex) {
        const indexUrl = repoConfig.pypiIndexUrl.endsWith('/pypi')
          ? `${repoConfig.pypiIndexUrl}/{package_name}/json`
          : repoConfig.pypiIndexUrl;
        micropip.set_index_urls?.(indexUrl);
      }
      syncMicropipCompat(false);
      if (ensureCustomLockfile) {
        python.runPython(`
import js as _js, micropip as _mp
_mgr = _mp._package_manager_singleton
if not getattr(_mgr, "_mc_lock_wrapped", False):
    _orig_install = _mgr.install
    async def _wrapped_install(*args, **kwargs):
        await _js.__mc_ensure_lockfile()
        return await _orig_install(*args, **kwargs)
    _mgr.install = _wrapped_install
    _mp.install = _wrapped_install
    _mgr._mc_lock_wrapped = True
`);
      }
    } finally {
      micropip.destroy?.();
    }
  }
}

async function sha256Hex(bytes) {
  if (globalThis.crypto?.subtle?.digest) {
    const buf = await globalThis.crypto.subtle.digest('SHA-256', bytes);
    return [...new Uint8Array(buf)].map(b => b.toString(16).padStart(2, '0')).join('');
  }
  return runPyWithGlobals(
    { __mc_hash_bytes: bytes },
    'import hashlib; hashlib.sha256(bytes(__mc_hash_bytes)).hexdigest()',
  );
}

async function installSharedLibraries(libs) {
  if (!libs.length) return;
  const dynlibDir = python._api.package_loader.get_install_dir('dynlib');
  const pendingDynlibs = [];
  for (const lib of libs) {
    const metadata = new Map([['INSTALLER', 'microcrab'], ['PYODIDE_SOURCE', 'py-env']]);
    const unpacked = python._api.package_loader.unpack_buffer.callKwargs({
      buffer: lib.data,
      filename: lib.filename,
      extract_dir: dynlibDir,
      metadata,
      calculate_dynlibs: true,
    });
    try {
      const list = typeof unpacked?.toJs === 'function' ? unpacked.toJs() : unpacked;
      if (Array.isArray(list)) {
        for (const soPath of list) pendingDynlibs.push(soPath);
      }
    } finally {
      unpacked?.destroy?.();
    }
  }
  for (const soPath of pendingDynlibs) {
    await python._api.loadDynlib(soPath);
  }
  if (python.loadedPackages) {
    for (const lib of libs) {
      python.loadedPackages[lib.name] = 'default channel';
    }
  }
}

async function installWheelEntry(FS, micropip, pkg, isCpython = false) {
  const installDirect = async () => {
    const siteDir = python._api.package_loader.get_install_dir('site');
    await python._api.install(
      pkg.data,
      pkg.filename,
      siteDir,
      new Map([['INSTALLER', 'microcrab'], ['PYODIDE_SOURCE', 'py-env']]),
    );
    if (python.loadedPackages) {
      python.loadedPackages[pkg.name] = 'default channel';
    }
  };
  if (isCpython) {
    await installDirect();
    return;
  }
  const target = '/py-env/wheels/' + pkg.filename;
  FS.writeFile(target, pkg.data);
  try {
    const res = micropip.install.callKwargs('emfs:' + target, { deps: false });
    if (res && typeof res.then === 'function') await res;
  } catch (err) {
    if (String(err?.message ?? err).includes('.dist-info directory not found')) {
      await installDirect();
      return;
    }
    throw err;
  }
}

async function restorePyEnv(FS, pyEnv) {
  const packages = Array.isArray(pyEnv?.packages) ? pyEnv.packages : [];
  if (!packages.length) return [];
  ensureDir(FS, '/py-env/wheels');
  const sharedLibs = packages.filter(p => (p.kind ?? 'wheel') === 'shared_library');
  const wheels = packages.filter(p => (p.kind ?? 'wheel') === 'wheel');
  const installed = [];
  for (const pkg of sharedLibs) {
    if (!(pkg.data instanceof Uint8Array) || !isSafeArchiveName(pkg.filename, '.zip')) {
      throw Error('Malformed stored Python shared library: ' + pkg.filename);
    }
  }
  await installSharedLibraries(sharedLibs);
  for (const pkg of sharedLibs) {
    installed.push({ kind: 'shared_library', name: pkg.name, version: pkg.version, filename: pkg.filename, sha256: pkg.sha256 });
  }
  const micropip = python.pyimport('micropip');
  try {
    for (const pkg of wheels) {
      if (!isCompatibleWheel(pkg.filename) || !(pkg.data instanceof Uint8Array)) {
        throw Error('Incompatible or malformed stored Python wheel: ' + pkg.filename);
      }
      await installWheelEntry(
        FS,
        micropip,
        pkg,
        resolveCpythonImports(normalizePkgName(pkg.name), new Map(), null) !== null,
      );
      installed.push({ kind: 'wheel', name: pkg.name, version: pkg.version, filename: pkg.filename, sha256: pkg.sha256 });
    }
  } finally {
    micropip.destroy?.();
  }
  return installed;
}

function pyParseRequirement(spec) {
  const res = runPyWithGlobals({ __mc_req_str: spec }, `
import json
from packaging.requirements import Requirement
_r = Requirement(__mc_req_str)
json.dumps({
    "name": _r.name,
    "specifier": str(_r.specifier),
    "extras": sorted(_r.extras),
    "marker": str(_r.marker) if _r.marker else None,
    "marker_matched": bool(_r.marker.evaluate()) if _r.marker else True,
})
`);
  return JSON.parse(res);
}

function pyVersionSatisfies(version, specifier) {
  if (!specifier) return true;
  try {
    return Boolean(runPyWithGlobals({ __mc_ver: version, __mc_spec: specifier }, `
from packaging.specifiers import SpecifierSet
from packaging.version import Version
SpecifierSet(__mc_spec).contains(Version(__mc_ver), prereleases=True)
`));
  } catch {
    return false;
  }
}

function pyExtractWheelRequires(bytes, extras) {
  const extrasProxy = python.toPy(extras ?? []);
  try {
    const jsonText = runPyWithGlobals({ __mc_whl_bytes: bytes, __mc_whl_extras: extrasProxy }, `
import io, json, zipfile
from email.parser import Parser
from packaging.requirements import Requirement
_reqs = []
_extras = set(__mc_whl_extras)
with zipfile.ZipFile(io.BytesIO(bytes(__mc_whl_bytes))) as _zf:
    _meta_name = next((n for n in _zf.namelist() if n.endswith(".dist-info/METADATA") and n.count("/") == 1), None)
    if _meta_name:
        _msg = Parser().parsestr(_zf.read(_meta_name).decode("utf-8", errors="replace"), headersonly=True)
        for _raw in _msg.get_all("Requires-Dist") or []:
            _req = Requirement(_raw)
            if _req.marker:
                _matched = _req.marker.evaluate({"extra": ""})
                if not _matched:
                    for _ex in _extras:
                        if _req.marker.evaluate({"extra": _ex}):
                            _matched = True
                            break
                if not _matched:
                    continue
            _reqs.append(_raw)
json.dumps(_reqs)
`);
    return JSON.parse(jsonText);
  } finally {
    extrasProxy?.destroy?.();
  }
}

function pySelectBestWheel(candidates, specifier) {
  // Single source of truth for wheel tag compatibility lives in PURE_WHEEL_RE / WASM_WHEEL_RE.
  const compatible = [];
  for (const item of candidates) {
    if (item?.yanked) continue;
    const fn = item?.filename ?? '';
    if (!fn || fn.includes('/') || fn.includes('\\')) continue;
    const isWasm = WASM_WHEEL_RE.test(fn);
    if (!isWasm && !PURE_WHEEL_RE.test(fn)) continue;
    compatible.push({ ...item, is_wasm: isWasm });
  }
  if (!compatible.length) return null;
  const chosen = runPyWithGlobals(
    { __mc_candidates_json: JSON.stringify(compatible), __mc_spec_str: specifier ?? '' },
    `
import json
from packaging.specifiers import SpecifierSet
from packaging.version import Version, InvalidVersion

_spec = SpecifierSet(__mc_spec_str) if __mc_spec_str else SpecifierSet()
_py_ver = Version("3.13.2")
_items = json.loads(__mc_candidates_json)
_allow_pre = bool(_spec.prereleases) if __mc_spec_str else False
_candidates = []
for _item in _items:
    _fn = _item["filename"]
    _rp = _item.get("requires_python")
    if _rp:
        try:
            if not SpecifierSet(_rp).contains(_py_ver, prereleases=True):
                continue
        except Exception:
            continue
    _ver_str = _item.get("version") or _fn.split("-")[1]
    try:
        _v = Version(_ver_str)
    except InvalidVersion:
        continue
    if __mc_spec_str and not _spec.contains(_v, prereleases=True):
        continue
    _prio = 3 if _item.get("is_wasm") else (2 if _fn.endswith("-py3-none-any.whl") else 1)
    _candidates.append((_v, _prio, _item))
_pool = _candidates if _allow_pre else [c for c in _candidates if not c[0].is_prerelease]
if not _pool:
    _pool = _candidates
_best = max(_pool, key=lambda c: (c[0], c[1]), default=None)
json.dumps(_best[2] if _best else None)
`,
  );
  return JSON.parse(chosen);
}

function pyParseSimpleHtmlLinks(htmlText, baseUrl) {
  const out = runPyWithGlobals({ __mc_html: htmlText, __mc_base_url: baseUrl }, `
import json
from html.parser import HTMLParser
from urllib.parse import unquote, urljoin, urlparse

class _P(HTMLParser):
    def __init__(self):
        super().__init__()
        self.links = []
        self._cur = None
    def handle_starttag(self, tag, attrs):
        if tag.lower() == "a":
            d = dict(attrs)
            href = d.get("href")
            if href:
                self._cur = {"href": href, "requires_python": d.get("data-requires-python"), "yanked": "data-yanked" in d, "text": ""}
    def handle_data(self, data):
        if self._cur is not None:
            self._cur["text"] += data
    def handle_endtag(self, tag):
        if tag.lower() == "a" and self._cur is not None:
            self.links.append(self._cur)
            self._cur = None

_p = _P()
_p.feed(__mc_html)
_out = []
for _l in _p.links:
    _full = urljoin(__mc_base_url, _l["href"])
    _parsed = urlparse(_full)
    _fn = unquote(_parsed.path.rsplit("/", 1)[-1] or _l["text"].strip())
    if not _fn.endswith(".whl"):
        continue
    _sha = None
    if _parsed.fragment.startswith("sha256="):
        _sha = _parsed.fragment[7:].lower()
    _parts = _fn[:-4].split("-")
    _ver = _parts[1] if len(_parts) >= 2 else ""
    _out.append({
        "filename": _fn,
        "url": _full.split("#", 1)[0],
        "version": _ver,
        "sha256": _sha,
        "requires_python": _l["requires_python"],
        "yanked": _l["yanked"],
    })
json.dumps(_out)
`);
  return JSON.parse(out);
}

async function fetchLockfileRaw(repoConfig, wispActive) {
  if (!repoConfig.lockfileUrl) return python._api?.lockfile;
  const reply = await fetchBrokerBytes(repoConfig.lockfileUrl, [], wispActive, 'custom lockfile');
  const lock = JSON.parse(decoder.decode(reply.body));
  const info = lock?.info;
  if (!info || info.python !== '3.13.2' || info.abi_version !== '2025_0' || info.platform !== 'emscripten_4_0_9' || !lock.packages || typeof lock.packages !== 'object') {
    throw Error('custom lockfile ABI mismatch: expected python=3.13.2, abi_version=2025_0, platform=emscripten_4_0_9');
  }
  return lock;
}

async function fetchActiveLockfile(repoConfig, wispActive) {
  const lock = await fetchLockfileRaw(repoConfig, wispActive);
  const map = new Map();
  for (const [key, entry] of Object.entries(lock?.packages ?? {})) {
    map.set(normalizePkgName(entry?.name ?? key), entry);
  }
  return map;
}

function resolveCpythonImports(normName, cpythonModules, lockMap) {
  if (cpythonModules.has(normName)) return cpythonModules.get(normName);
  const lockEntry = lockMap?.get(normName);
  if (lockEntry?.package_type === 'cpython_module') {
    return Array.isArray(lockEntry.imports) ? lockEntry.imports : [];
  }
  for (const [key, entry] of Object.entries(python._api?.lockfile?.packages ?? {})) {
    if (normalizePkgName(entry?.name ?? key) === normName && entry?.package_type === 'cpython_module') {
      return Array.isArray(entry.imports) ? entry.imports : [];
    }
  }
  return null;
}

async function queryPypiCandidates(normName, repoConfig, wispActive) {
  const isJsonApi = repoConfig.pypiIndexUrl.endsWith('/pypi');
  if (isJsonApi) {
    const url = `${repoConfig.pypiIndexUrl}/${normName}/json`;
    const reply = await fetchBrokerBytes(url, [['Accept', 'application/json']], wispActive, `PyPI JSON for ${normName}`);
    const data = JSON.parse(decoder.decode(reply.body));
    const candidates = [];
    for (const [version, files] of Object.entries(data?.releases ?? {})) {
      if (!Array.isArray(files)) continue;
      for (const f of files) {
        if (!f || f.packagetype !== 'bdist_wheel' || typeof f.filename !== 'string' || typeof f.url !== 'string') continue;
        candidates.push({
          filename: f.filename,
          url: f.url,
          version,
          sha256: typeof f.digests?.sha256 === 'string' ? f.digests.sha256.toLowerCase() : null,
          requires_python: f.requires_python ?? null,
          yanked: Boolean(f.yanked),
        });
      }
    }
    return candidates;
  }
  const baseUrl = `${repoConfig.pypiIndexUrl}/${normName}/`;
  const reply = await fetchBrokerBytes(
    baseUrl,
    [['Accept', 'application/vnd.pypi.simple.v1+json, text/html;q=0.9']],
    wispActive,
    `PyPI Simple for ${normName}`,
  );
  const text = decoder.decode(reply.body);
  const contentType = (reply.headers ?? []).find(([k]) => k.toLowerCase() === 'content-type')?.[1] ?? '';
  if (contentType.includes('application/vnd.pypi.simple.v1+json') || text.trimStart().startsWith('{')) {
    const data = JSON.parse(text);
    const candidates = [];
    for (const f of data?.files ?? []) {
      if (!f || typeof f.filename !== 'string' || !f.filename.endsWith('.whl') || typeof f.url !== 'string') continue;
      const resolvedUrl = new URL(f.url, reply.url || baseUrl).href;
      const parts = f.filename.slice(0, -4).split('-');
      candidates.push({
        filename: f.filename,
        url: resolvedUrl,
        version: parts.length >= 2 ? parts[1] : '',
        sha256: typeof f.hashes?.sha256 === 'string' ? f.hashes.sha256.toLowerCase() : null,
        requires_python: f['requires-python'] ?? null,
        yanked: Boolean(f.yanked),
      });
    }
    return candidates;
  }
  return pyParseSimpleHtmlLinks(text, reply.url || baseUrl);
}

async function resolveDirectWheel(FS, spec, isHttpUrl, wispActive) {
  let filename, bytes;
  if (isHttpUrl) {
    const parsed = new URL(spec);
    filename = decodeURIComponent(parsed.pathname.split('/').pop() ?? '');
    if (!isCompatibleWheel(filename)) {
      throw Error(`unsupported or incompatible wheel '${filename}'`);
    }
    const reply = await fetchBrokerBytes(spec, [], wispActive, filename);
    bytes = reply.body;
  } else {
    const path = spec.startsWith('/') ? spec : (FS.cwd() + '/' + spec);
    const raw = normalizeCwd(path);
    if (raw === '/workspace') {
      throw Error(`invalid local wheel path: ${spec}`);
    }
    try {
      bytes = new Uint8Array(FS.readFile(raw));
    } catch {
      throw Error(`local wheel not found: ${spec}`);
    }
    filename = raw.split('/').pop() ?? '';
    if (!isCompatibleWheel(filename)) {
      throw Error(`incompatible wheel ABI for Pyodide 0.29.3: ${filename}`);
    }
  }
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_PY_ENV_ENTRY) {
    throw Error(`wheel exceeds size limits: ${filename}`);
  }
  const identity = parseWheelIdentity(filename);
  if (!identity) {
    throw Error(`invalid wheel filename: ${filename}`);
  }
  if (BUNDLED_PACKAGES.has(identity.name)) {
    throw Error(`cannot replace bundled package '${identity.name}' via direct wheel install`);
  }
  const sha256 = await sha256Hex(bytes);
  return {
    item: {
      kind: 'wheel',
      name: identity.name,
      version: identity.version,
      filename,
      size: bytes.byteLength,
      abi: identity.abi,
      sha256,
      data: bytes,
    },
    bytes,
  };
}

async function resolveLockfilePackage(normName, lockEntry, repoConfig, wispActive) {
  const pkgType = lockEntry.package_type ?? 'package';
  const isSharedLib = pkgType === 'shared_library';
  if (!isSharedLib && pkgType !== 'package' && pkgType !== 'cpython_module') {
    throw Error(`unsupported lockfile package_type '${pkgType}' for ${normName}`);
  }
  const fileName = lockEntry.file_name;
  if (!isSafeArchiveName(fileName, isSharedLib ? '.zip' : '.whl')) {
    throw Error(`unsafe or unsupported lockfile archive '${fileName}' for ${normName}`);
  }
  const expectedSha = typeof lockEntry.sha256 === 'string' ? lockEntry.sha256.toLowerCase() : '';
  if (!/^[a-f0-9]{64}$/.test(expectedSha)) {
    throw Error(`lockfile entry '${normName}' missing valid SHA-256 digest`);
  }
  let wheelIdentity = null;
  if (!isSharedLib) {
    wheelIdentity = parseWheelIdentity(fileName);
    if (!wheelIdentity || wheelIdentity.name !== normName || wheelIdentity.version !== lockEntry.version) {
      throw Error(`lockfile wheel metadata mismatch for '${fileName}'`);
    }
  }
  const downloadUrl = new URL(fileName, repoConfig.pyodideBaseUrl).href;
  const reply = await fetchBrokerBytes(downloadUrl, [], wispActive, fileName);
  const bytes = reply.body;
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_PY_ENV_ENTRY) {
    throw Error(`package exceeds size limits: ${fileName}`);
  }
  const actualSha = await sha256Hex(bytes);
  if (actualSha !== expectedSha) {
    throw Error(`SHA-256 mismatch for ${fileName}: expected ${expectedSha.slice(0, 12)}, got ${actualSha.slice(0, 12)}`);
  }
  return {
    pkgType,
    item: {
      kind: isSharedLib ? 'shared_library' : 'wheel',
      name: normName,
      version: lockEntry.version,
      filename: fileName,
      size: bytes.byteLength,
      abi: isSharedLib ? 'emscripten_4_0_9' : wheelIdentity.abi,
      sha256: actualSha,
      data: bytes,
    },
  };
}

async function resolvePypiPackage(normName, rawSpec, req, repoConfig, wispActive) {
  const candidates = await queryPypiCandidates(normName, repoConfig, wispActive);
  const chosen = pySelectBestWheel(candidates, req.specifier);
  if (!chosen) {
    throw Error(`no compatible wheel found for '${rawSpec}'`);
  }
  if (!isSafeArchiveName(chosen.filename, '.whl')) {
    throw Error(`unsafe or incompatible wheel filename '${chosen.filename}'`);
  }
  const identity = parseWheelIdentity(chosen.filename);
  if (!identity || identity.name !== normName || BUNDLED_PACKAGES.has(identity.name)) {
    throw Error(`wheel '${chosen.filename}' does not match requested package '${normName}'`);
  }
  const reply = await fetchBrokerBytes(chosen.url, [], wispActive, chosen.filename);
  const bytes = reply.body;
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_PY_ENV_ENTRY) {
    throw Error(`wheel exceeds size limits: ${chosen.filename}`);
  }
  const actualSha = await sha256Hex(bytes);
  if (chosen.sha256 && actualSha !== chosen.sha256) {
    throw Error(`SHA-256 mismatch for ${chosen.filename}: expected ${chosen.sha256.slice(0, 12)}, got ${actualSha.slice(0, 12)}`);
  }
  return {
    item: {
      kind: 'wheel',
      name: identity.name,
      version: identity.version,
      filename: chosen.filename,
      size: bytes.byteLength,
      abi: identity.abi,
      sha256: actualSha,
      data: bytes,
    },
    bytes,
  };
}

async function handlePackageCommand(FS, cmd, args, pyEnv, repoConfig, wispActive, stdoutWrite, stderrWrite) {
  const installed = new Map((pyEnv?.packages ?? []).map(p => [normalizePkgName(p.name), p]));
  const sub = args[0] ?? '';
  if (sub === '--version' || sub === '-V') {
    stdoutWrite('pip (micropip 0.11.0, Pyodide 0.29.3)\n');
    return { status: 0, pyEnvUpdates: [] };
  }
  if (sub === 'list' || sub === 'freeze') {
    const rows = [
      { name: 'micropip', version: '0.11.0' },
      { name: 'packaging', version: '24.2' },
      { name: 'numpy', version: '2.2.5' },
      ...[...installed.values()].map(p => ({ name: p.name, version: p.version })),
    ];
    const seen = new Set();
    for (const row of rows) {
      if (seen.has(row.name)) continue;
      seen.add(row.name);
      stdoutWrite(`${row.name}==${row.version}\n`);
    }
    return { status: 0, pyEnvUpdates: [] };
  }
  if (sub !== 'install') {
    stderrWrite(`${cmd}: unsupported subcommand '${sub}' in browser Python\n`);
    return { status: 2, pyEnvUpdates: [] };
  }
  const specs = [];
  let noDeps = false;
  let upgrade = false;
  for (let i = 1; i < args.length; i++) {
    const arg = args[i];
    if (arg === '--no-deps') noDeps = true;
    else if (arg === '-U' || arg === '--upgrade') upgrade = true;
    else if (arg === '-q' || arg === '--quiet') continue;
    else if (arg.startsWith('-')) {
      stderrWrite(`${cmd}: unsupported option '${arg}' in browser Python\n`);
      return { status: 2, pyEnvUpdates: [] };
    } else specs.push(arg);
  }
  if (!specs.length) {
    stderrWrite(`${cmd}: install requires at least one package name, wheel path, or URL\n`);
    return { status: 2, pyEnvUpdates: [] };
  }

  let lockMap = null;
  const resolved = new Map();
  const cpythonModules = new Map();

  try {
    ensureDir(FS, '/py-env/wheels');
    const queue = [];

    for (const spec of specs) {
      const isHttpUrl = spec.startsWith('https://') || (wispActive && spec.startsWith('http://'));
      const isLocalWheel = !isHttpUrl && (spec.endsWith('.whl') || spec.startsWith('/') || spec.startsWith('./') || spec.startsWith('../'));
      if (isHttpUrl || isLocalWheel) {
        const { item, bytes } = await resolveDirectWheel(FS, spec, isHttpUrl, wispActive);
        resolved.set(item.name, item);
        if (!noDeps) {
          for (const dep of pyExtractWheelRequires(bytes, [])) queue.push(dep);
        }
      } else {
        queue.push(spec);
      }
    }

    const extrasSeen = new Set();
    const enqueueExtras = (pkg, extras) => {
      if (noDeps || !extras?.length || !pkg || pkg.kind === 'shared_library' || !(pkg.data instanceof Uint8Array)) return;
      for (const ex of extras) {
        const key = `${normalizePkgName(pkg.name)}[${ex}]`;
        if (extrasSeen.has(key)) continue;
        extrasSeen.add(key);
        for (const dep of pyExtractWheelRequires(pkg.data, [ex])) queue.push(dep);
      }
    };

    while (queue.length > 0) {
      const rawSpec = queue.shift();
      let req;
      try {
        req = pyParseRequirement(rawSpec);
      } catch (err) {
        throw Error(`invalid requirement '${rawSpec}': ${err?.message ?? err}`);
      }
      if (!req.marker_matched) continue;
      const normName = normalizePkgName(req.name);
      if (BUNDLED_PACKAGES.has(normName)) {
        if (specs.includes(rawSpec)) {
          stdoutWrite(`Requirement already satisfied: ${normName} (bundled)\n`);
        }
        continue;
      }
      if (resolved.has(normName)) {
        const existing = resolved.get(normName);
        if (req.specifier && !pyVersionSatisfies(existing.version, req.specifier)) {
          throw Error(`conflicting versions for ${normName}: ${existing.version} does not satisfy ${req.specifier}`);
        }
        enqueueExtras(existing, req.extras);
        continue;
      }
      if (!upgrade && installed.has(normName)) {
        const existing = installed.get(normName);
        if (pyVersionSatisfies(existing.version, req.specifier)) {
          if (specs.includes(rawSpec)) {
            stdoutWrite(`Requirement already satisfied: ${normName}==${existing.version}\n`);
          }
          enqueueExtras(existing, req.extras);
          continue;
        }
      }
      if (resolved.size >= MAX_RESOLVED_PACKAGES) {
        throw Error(`resolved package limit exceeded (${MAX_RESOLVED_PACKAGES})`);
      }

      if (lockMap === null) {
        lockMap = await fetchActiveLockfile(repoConfig, wispActive);
      }
      const lockEntry = lockMap?.get(normName);
      if (lockEntry && pyVersionSatisfies(lockEntry.version, req.specifier)) {
        const { pkgType, item } = await resolveLockfilePackage(normName, lockEntry, repoConfig, wispActive);
        resolved.set(normName, item);
        if (pkgType === 'cpython_module') {
          cpythonModules.set(normName, Array.isArray(lockEntry.imports) ? lockEntry.imports : []);
        }
        if (!noDeps && Array.isArray(lockEntry.depends)) {
          for (const dep of lockEntry.depends) queue.push(dep);
        }
        enqueueExtras(item, req.extras);
        continue;
      }

      const { item, bytes } = await resolvePypiPackage(normName, rawSpec, req, repoConfig, wispActive);
      resolved.set(item.name, item);
      if (!noDeps) {
        for (const dep of pyExtractWheelRequires(bytes, req.extras)) queue.push(dep);
      }
    }
  } catch (err) {
    stderrWrite(`${cmd}: ${err?.message ?? err}\n`);
    return { status: 1, pyEnvUpdates: [] };
  }

  const updates = [...resolved.values()];
  if (!updates.length) {
    return { status: 0, pyEnvUpdates: [] };
  }

  const sharedLibs = updates.filter(u => u.kind === 'shared_library');
  const wheels = updates.filter(u => u.kind !== 'shared_library');
  try {
    await installSharedLibraries(sharedLibs);
  } catch (err) {
    stderrWrite(`${cmd}: failed to install shared libraries: ${err?.message ?? err}\n`);
    return { status: 1, pyEnvUpdates: [] };
  }
  const micropip = python.pyimport('micropip');
  try {
    for (const whl of wheels) {
      if (installed.has(normalizePkgName(whl.name))) {
        runPyWithGlobals({ __mc_rm_pkg: whl.name }, `
import importlib.metadata as _im, shutil as _shutil
from packaging.utils import canonicalize_name as _cn
_target = _cn(__mc_rm_pkg)
for _d in list(_im.distributions()):
    _name = _d.metadata.get("Name")
    if _name and _cn(_name) == _target and str(_d._path).endswith(".dist-info"):
        _shutil.rmtree(_d._path, ignore_errors=True)
`);
      }
      try {
        await installWheelEntry(
          FS,
          micropip,
          whl,
          resolveCpythonImports(normalizePkgName(whl.name), cpythonModules, lockMap) !== null,
        );
      } catch (err) {
        stderrWrite(`${cmd}: failed to install ${whl.filename}: ${err?.message ?? err}\n`);
        return { status: 1, pyEnvUpdates: [] };
      }
    }
  } finally {
    micropip.destroy?.();
  }

  const mergedChecks = new Map();
  for (const p of installed.values()) mergedChecks.set(normalizePkgName(p.name), p);
  for (const p of updates) mergedChecks.set(normalizePkgName(p.name), p);
  const checkWheels = [...mergedChecks.values()].filter(p => (p.kind ?? 'wheel') !== 'shared_library');
  if (checkWheels.length && lockMap === null && repoConfig.lockfileUrl) {
    // Direct wheel installs skip lockfile lookup; fetch lazily if any persisted wheel lacks dist-info.
    const missingNames = checkWheels
      .filter(p => resolveCpythonImports(normalizePkgName(p.name), cpythonModules, null) === null)
      .map(p => p.name);
    if (missingNames.length) {
      const namesProxy = python.toPy(missingNames);
      let anyMissing = false;
      try {
        anyMissing = Boolean(runPyWithGlobals({ __mc_chk_names: namesProxy }, `
from importlib.metadata import distribution, PackageNotFoundError
_miss = False
for _n in __mc_chk_names:
    try:
        distribution(_n)
    except PackageNotFoundError:
        _miss = True
        break
_miss
`));
      } finally {
        namesProxy?.destroy?.();
      }
      if (anyMissing) {
        lockMap = await fetchActiveLockfile(repoConfig, wispActive).catch(() => null);
      }
    }
  }
  const allWheelChecks = checkWheels.map(p => [
    p.name,
    p.version,
    resolveCpythonImports(normalizePkgName(p.name), cpythonModules, lockMap),
  ]);
  if (allWheelChecks.length) {
    const pkgsProxy = python.toPy(allWheelChecks);
    try {
      runPyWithGlobals({ __mc_packages: pkgsProxy, __mc_no_deps: noDeps }, `
import importlib
from importlib.metadata import distribution, PackageNotFoundError
from packaging.requirements import Requirement
from packaging.version import Version
for _name, _version, _cpython_imports in __mc_packages:
    try:
        _dist = distribution(_name)
    except PackageNotFoundError:
        if _cpython_imports is not None:
            for _mod in _cpython_imports:
                importlib.import_module(_mod)
            continue
        raise ValueError(f"Package metadata missing after install: {_name}") from None
    if Version(_dist.version) != Version(_version):
        raise ValueError(f"Installed version differs for {_name}")
    if __mc_no_deps:
        continue
    for _raw in _dist.requires or ():
        _req = Requirement(_raw)
        if _req.marker and not _req.marker.evaluate():
            continue
        try:
            _actual = distribution(_req.name).version
        except PackageNotFoundError:
            raise ValueError(f"Include a compatible wheel for {_req} required by {_name}") from None
        if not _req.specifier.contains(_actual, prereleases=True):
            raise ValueError(f"{_name} requires {_req}, found {_actual}")
`);
    } catch (error) {
      stderrWrite(String(error.message) + '\n');
      return { status: 1, pyEnvUpdates: [] };
    } finally {
      pkgsProxy?.destroy?.();
    }
  }
  for (const pkg of updates) stdoutWrite(`Successfully installed ${pkg.name}-${pkg.version}\n`);
  return { status: 0, pyEnvUpdates: updates };
}

async function boot({ files, pyEnv, generation }) {
  started = true;
  const loaderBytes = files.get('pyodide/python.mjs');
  if (!loaderBytes) throw Error('Missing verified python.mjs loader');
  const url = URL.createObjectURL(new Blob([loaderBytes], { type: 'text/javascript' }));
  try {
    const { loadPython } = await import(url);
    python = await loadPython(files);
  } finally {
    URL.revokeObjectURL(url);
  }
  await python.loadPackage(['packaging', 'micropip', 'numpy']);
  const FS = python.FS;
  ensureDir(FS, '/workspace');
  ensureDir(FS, '/py-env/wheels');
  await restorePyEnv(FS, pyEnv);
  self.postMessage({ type: 'ready', version: '0.29.3', python: '3.13.2', generation });
}

async function runInvocation(job) {
  if (!python || running) throw Error('Python Worker is not available for a new invocation');
  running = true;
  self.fetch = invocationFetch;
  const repoConfig = resolveRepoConfig(job.pythonRepo);
  applyRepoConfig(repoConfig, Boolean(job.wispActive));
  if (job.wispActive) {
    installWispTcpBridge();
    python.runPython(WISP_SOCKET_SHIM);
  }
  const runId = job.run_id;
  const FS = python.FS;
  const outChunks = [];
  const errChunks = [];
  let outBytes = 0;
  let errBytes = 0;
  const pushOut = text => {
    const bytes = typeof text === 'string' ? encoder.encode(text) : text;
    if (outBytes + bytes.length > MAX_OUTPUT) throw Error('Python stdout quota exceeded');
    outChunks.push(bytes);
    outBytes += bytes.length;
  };
  const pushErr = text => {
    const bytes = typeof text === 'string' ? encoder.encode(text) : text;
    if (errBytes + bytes.length > MAX_OUTPUT) throw Error('Python stderr quota exceeded');
    errChunks.push(bytes);
    errBytes += bytes.length;
  };
  const concat = (chunks, total) => {
    const out = new Uint8Array(total);
    let offset = 0;
    for (const c of chunks) { out.set(c, offset); offset += c.length; }
    return out;
  };
  try {
    // Restore workspace snapshot cleanly before snapshotting baseline.
    for (const row of job.files ?? []) {
      if (row.kind === 'directory') ensureDir(FS, row.path);
      else {
        const parent = row.path.slice(0, row.path.lastIndexOf('/'));
        if (parent) ensureDir(FS, parent);
        FS.writeFile(row.path, row.data);
      }
    }
    const before = snapshotWorkspace(FS);
    const cwd = normalizeCwd(job.cwd);
    ensureDir(FS, cwd);
    FS.chdir(cwd);
    const argv = Array.isArray(job.argv) && job.argv.length ? job.argv : ['python3'];
    const cmd = argv[0].split('/').pop();
    const args = argv.slice(1);
    const stdinBytes = job.stdin instanceof Uint8Array ? job.stdin : new Uint8Array();
    const env = job.env && typeof job.env === 'object' ? job.env : {};

    let status = 0;
    let pyEnvUpdates = [];
    if (cmd === 'pip' || cmd === 'micropip' || (args[0] === '-m' && args[1] === 'pip')) {
      const pipArgs = cmd === 'pip' || cmd === 'micropip' ? args : args.slice(2);
      const res = await handlePackageCommand(FS, cmd, pipArgs, job.pyEnv, repoConfig, Boolean(job.wispActive), pushOut, pushErr);
      status = res.status;
      pyEnvUpdates = res.pyEnvUpdates;
    } else if (args[0] === '-V' || args[0] === '--version') {
      pushOut('Python 3.13.2\n');
      status = 0;
    } else {
      let mode = 'stdin', target = '', pyArgs = [];
      if (args[0] === '-c') {
        if (args.length < 2) {
          pushErr('Argument expected for the -c option\n');
          status = 2;
          mode = 'done';
        } else {
          mode = 'code';
          target = args[1];
          pyArgs = ['-c', ...args.slice(2)];
        }
      } else if (args[0] === '-m') {
        if (args.length < 2) {
          pushErr('Argument expected for the -m option\n');
          status = 2;
          mode = 'done';
        } else {
          mode = 'module';
          target = args[1];
          pyArgs = [args[1], ...args.slice(2)];
        }
      } else if (!args.length || args[0] === '-') {
        mode = 'stdin';
        pyArgs = ['-'];
      } else if (args[0].startsWith('-')) {
        pushErr(`Unknown option: ${args[0]}\n`);
        status = 2;
        mode = 'done';
      } else {
        mode = 'file';
        target = args[0];
        pyArgs = [target, ...args.slice(1)];
      }
      if (mode !== 'done') {
        const stdinText = stdinBytes.length ? decoder.decode(stdinBytes) : '';
        const argvProxy = python.toPy(pyArgs);
        const envProxy = python.toPy(env);
        python.globals.set('__mc_mode', mode);
        python.globals.set('__mc_target', target);
        python.globals.set('__mc_argv', argvProxy);
        python.globals.set('__mc_env', envProxy);
        python.globals.set('__mc_stdin', stdinText);
        python.globals.set('__mc_cwd', cwd);
        const runner = `
import ast, io, os, runpy, sys, traceback
_run_mode = __mc_mode
_run_target = __mc_target
_run_argv = list(__mc_argv)
_run_env = dict(__mc_env)
_run_stdin = __mc_stdin
_run_cwd = __mc_cwd
for _tmp in ("__mc_mode", "__mc_target", "__mc_argv", "__mc_env", "__mc_stdin", "__mc_cwd"):
    globals().pop(_tmp, None)
for _k, _v in _run_env.items():
    if isinstance(_k, str) and isinstance(_v, str) and not _k.startswith("__"):
        os.environ[_k] = _v
os.chdir(_run_cwd)
if _run_cwd not in sys.path:
    sys.path.insert(0, _run_cwd)
sys.argv = _run_argv
_out = io.StringIO()
_err = io.StringIO()
_old_out, _old_err, _old_in = sys.stdout, sys.stderr, sys.stdin
sys.stdout, sys.stderr, sys.stdin = _out, _err, io.StringIO(_run_stdin)
_status = 0
try:
    _ns = {"__name__": "__main__", "__package__": None}
    if _run_mode in ("code", "stdin"):
        _src, _filename = (_run_target, "<string>") if _run_mode == "code" else (_run_stdin, "<stdin>")
        _result = eval(compile(_src, _filename, "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT), _ns)
        if _result is not None:
            await _result
    elif _run_mode == "module":
        runpy.run_module(_run_target, run_name="__main__", alter_sys=True)
    elif _run_mode == "file":
        with open(_run_target, "rb") as _f:
            _src = _f.read()
        _ns["__file__"] = _run_target
        _result = eval(compile(_src, _run_target, "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT), _ns)
        if _result is not None:
            await _result
except SystemExit as _e:
    if _e.code is None:
        _status = 0
    elif isinstance(_e.code, int):
        _status = _e.code
    else:
        _err.write(str(_e.code) + "\\n")
        _status = 1
except BaseException:
    traceback.print_exc(file=_err)
    _status = 1
finally:
    sys.stdout, sys.stderr, sys.stdin = _old_out, _old_err, _old_in
(_status, _out.getvalue(), _err.getvalue())
`;
        let tuple;
        try {
          tuple = await python.runPythonAsync(runner);
          const [code, outText, errText] = tuple.toJs();
          status = Number.isInteger(code) ? code : 1;
          if (outText) pushOut(outText);
          if (errText) pushErr(errText);
        } finally {
          tuple?.destroy?.();
          for (const key of ['__mc_mode', '__mc_target', '__mc_argv', '__mc_env', '__mc_stdin', '__mc_cwd']) {
            try { if (python.globals.has?.(key)) python.globals.delete?.(key); } catch {}
          }
          argvProxy?.destroy?.();
          envProxy?.destroy?.();
        }
      }
    }
    const after = snapshotWorkspace(FS);
    const changes = computeChanges(before, after);
    self.postMessage({
      type: 'python_done',
      run_id: runId,
      status,
      stdout: concat(outChunks, outBytes),
      stderr: decoder.decode(concat(errChunks, errBytes)),
      changes,
      pyEnvUpdates,
    });
  } catch (error) {
    self.postMessage({
      type: 'python_done',
      run_id: runId,
      status: 1,
      stdout: new Uint8Array(),
      stderr: String(error?.message ?? error) + '\n',
      changes: [],
      pyEnvUpdates: [],
    });
  }
}

self.onmessage = async ({ data }) => {
  try {
    if (data.type === 'boot' && !started) await boot(data);
    else if (data.type === 'run' && python && !running) await runInvocation(data);
    else if (data.type === 'http_response' && httpWaiters.has(data.id)) {
      const waiter = httpWaiters.get(data.id);
      httpWaiters.delete(data.id);
      waiter.resolve(data.error ? { error: data.error, status: 0 } :
        data.response);
    }
    else if (data.type === 'tcp_response' && tcpWaiters.has(data.id)) {
      const waiter = tcpWaiters.get(data.id);
      tcpWaiters.delete(data.id);
      waiter.resolve(data);
    }
  } catch (error) {
    self.postMessage({ type: 'failed', message: String(error?.message ?? error) });
  }
};
