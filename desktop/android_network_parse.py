"""Чистые ограниченные парсеры вывода сетевой диагностики Android по USB ADB."""

from __future__ import annotations

from dataclasses import dataclass
from ipaddress import ip_address
import re


# Ограничения для защиты от чрезмерного потребления памяти и длинных строк.
MAX_INPUT_CHARS = 524_288
MAX_LINE_CHARS = 16_384
MAX_NETWORK_ROWS = 64
MAX_DNS_SERVERS = 16
MAX_SSID_LEN = 64

KNOWN_TRANSPORTS = frozenset({"WIFI", "CELLULAR", "ETHERNET", "VPN", "BLUETOOTH"})
REDACTED_SSIDS = frozenset(
    {"", "<unknown ssid>", "<redacted>", "redacted", "<unknown>", "unknown ssid"}
)

_ACTIVE_DEFAULT_RE = re.compile(r"^Active default network:\s*(\S+)\s*$")
_NETWORK_ID_OLD_RE = re.compile(r"^network\{([0-9]{1,20})\}")
_NETWORK_ID_NEW_RE = re.compile(
    r"^\[[A-Z][A-Z0-9_]{0,31}(?: [^\]\r\n]{0,120})? - ([0-9]{1,20})\]"
)
_CAPABILITIES_RE = re.compile(r"\bCapabilities:\s*([A-Z0-9_&]+)")
_TRANSPORTS_RE = re.compile(r"\bTransports:\s*([A-Z0-9_|]+)")
_DNS_ADDRESSES_RE = re.compile(r"\bDnsAddresses:\s*\[([^\]\r\n]*)\]")
_USE_PRIVATE_DNS_RE = re.compile(r"\b(?:UsePrivateDns|PrivateDnsActive):\s*(true|false)\b", re.IGNORECASE)

_WIFI_CONNECTED_RE = re.compile(r'^Wifi is connected to "((?:[^"\\]|\\.)*)"\s*$')
_WIFI_DISCONNECTED_RE = re.compile(r"^Wifi is (?:not connected|disabled)\s*$")


@dataclass(frozen=True)
class ConnectivityReading:
    """Результат разбора состояния сетевых подключений Android."""

    default_transport: str | None = None
    vpn: bool | None = None
    dns_servers: tuple[str, ...] | None = None
    private_dns_active: bool | None = None
    internet_status: str | None = None


@dataclass(frozen=True)
class _ParsedAgentRow:
    """Внутреннее представление разобранной строки NetworkAgentInfo."""

    network_id: str
    transports: frozenset[str]
    dns_servers: tuple[str, ...] | None
    private_dns_active: bool | None
    internet_status: str | None


def _extract_braced(text: str, marker: str) -> str | None:
    """Извлекает содержимое сбалансированного блока после маркера со скобкой."""
    idx = text.find(marker)
    if idx == -1:
        return None
    brace_start = text.find("{", idx)
    if brace_start == -1:
        return None
    depth = 0
    for pos in range(brace_start, len(text)):
        ch = text[pos]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[brace_start + 1 : pos]
    return None


def _is_balanced_agent(line: str) -> bool:
    """Проверяет, что строка является цельной записью NetworkAgentInfo{...}."""
    if not line.startswith("NetworkAgentInfo{") or not line.endswith("}"):
        return False
    depth = 0
    for pos, ch in enumerate(line):
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth < 0:
                return False
            if depth == 0 and pos != len(line) - 1:
                return False
    return depth == 0


def _parse_dns_servers(lp_body: str | None) -> tuple[str, ...] | None:
    """Разбирает и нормализует IPv4/IPv6 адреса DNS из блока LinkProperties."""
    if lp_body is None:
        return None
    match = _DNS_ADDRESSES_RE.search(lp_body)
    if match is None:
        return None
    raw_items = [tok for tok in re.split(r"[\s,]+", match.group(1).strip()) if tok]
    if not raw_items:
        return ()
    if len(raw_items) > MAX_DNS_SERVERS:
        return None
    result: list[str] = []
    seen: set[str] = set()
    for item in raw_items:
        candidate = item.removeprefix("/")
        _, has_scope, scope = candidate.partition("%")
        if has_scope and not re.fullmatch(r"[A-Za-z0-9_.-]{1,32}", scope):
            return None
        try:
            normalized = str(ip_address(candidate))
        except ValueError:
            return None
        if normalized not in seen:
            seen.add(normalized)
            result.append(normalized)
    return tuple(result)


def _parse_private_dns(lp_body: str | None) -> bool | None:
    """Определяет явный статус Private DNS, не домысливая опущенный false."""
    if lp_body is None:
        return None
    signals: set[bool] = set()
    for match in _USE_PRIVATE_DNS_RE.finditer(lp_body):
        signals.add(match.group(1).lower() == "true")
    if len(signals) == 1:
        return next(iter(signals))
    return None


def _parse_agent_row(line: str) -> _ParsedAgentRow | None:
    """Разбирает одну строку NetworkAgentInfo из секции Current Networks."""
    if len(line) > MAX_LINE_CHARS or not _is_balanced_agent(line):
        return None
    contents = line.removeprefix("NetworkAgentInfo{")
    id_match = _NETWORK_ID_OLD_RE.match(contents) or _NETWORK_ID_NEW_RE.match(contents)
    if id_match is None:
        return None
    network_id = id_match.group(1)

    nc_body = _extract_braced(line, "nc{")
    if nc_body is None:
        return None
    transports_match = _TRANSPORTS_RE.search(nc_body)
    if transports_match is None:
        return None
    raw_transports = transports_match.group(1).split("|")
    if not raw_transports or any(not tok for tok in raw_transports):
        return None

    match = _CAPABILITIES_RE.search(nc_body)
    capabilities = set(match[1].split("&")) if match else set()
    internet_status = None
    if "CAPTIVE_PORTAL" in capabilities:
        internet_status = "captive_portal"
    elif "VALIDATED" in capabilities:
        internet_status = "validated"
    elif "INTERNET" in capabilities:
        internet_status = "not_validated"

    lp_body = _extract_braced(line, "lp{")
    return _ParsedAgentRow(
        network_id=network_id,
        transports=frozenset(raw_transports),
        dns_servers=_parse_dns_servers(lp_body),
        private_dns_active=_parse_private_dns(lp_body),
        internet_status=internet_status,
    )


def _select_default_transport(transports: frozenset[str]) -> str | None:
    """Возвращает известный верхнерегистровый транспорт по умолчанию или None."""
    if "VPN" in transports and transports.issubset(KNOWN_TRANSPORTS):
        return "VPN"
    if len(transports) == 1:
        only = next(iter(transports))
        if only in KNOWN_TRANSPORTS:
            return only
    return None


def parse_connectivity(text: str) -> ConnectivityReading:
    """Разбирает вывод `dumpsys connectivity` в ограниченную структуру ConnectivityReading."""
    if not isinstance(text, str) or not text or len(text) > MAX_INPUT_CHARS:
        return ConnectivityReading()

    lines = text.splitlines()
    default_tokens: list[str] = []
    current_headers: list[int] = []

    for idx, raw_line in enumerate(lines):
        if len(raw_line) > MAX_LINE_CHARS:
            return ConnectivityReading()
        if not raw_line or raw_line[0].isspace():
            continue
        stripped = raw_line.rstrip()
        default_match = _ACTIVE_DEFAULT_RE.match(stripped)
        if default_match is not None:
            default_tokens.append(default_match.group(1))
        elif stripped == "Current Networks:":
            current_headers.append(idx)

    # Разбор идентификатора сети по умолчанию.
    default_id: str | None = None
    default_is_none = False
    if len(default_tokens) == 1:
        token = default_tokens[0]
        if token.lower() == "none":
            default_is_none = True
        elif re.fullmatch(r"[0-9]{1,20}", token):
            default_id = token

    # Разбор только секции Current Networks, игнорируя Status/History/NetworkRequests.
    if len(current_headers) != 1:
        return ConnectivityReading(
            default_transport="NONE" if default_is_none else None,
        )

    start_idx = current_headers[0] + 1
    raw_rows: list[str] = []
    section_closed_by_header = False
    primary_indent: int | None = None
    for raw_line in lines[start_idx:]:
        if not raw_line.strip():
            continue
        if not raw_line[0].isspace():
            section_closed_by_header = True
            break
        indent = len(raw_line) - len(raw_line.lstrip())
        if primary_indent is None:
            primary_indent = indent
        if indent > primary_indent and raw_rows and raw_rows[-1].startswith("NetworkAgentInfo{"):
            continue  # Requests и Inactivity Timers относятся к предыдущему агенту.
        raw_rows.append(raw_line.strip())
        if len(raw_rows) > MAX_NETWORK_ROWS:
            return ConnectivityReading(
                default_transport="NONE" if default_is_none else None,
            )

    parsed_rows: list[_ParsedAgentRow] = []
    all_rows_supported = True
    for row in raw_rows:
        parsed = _parse_agent_row(row)
        if parsed is None:
            all_rows_supported = False
        else:
            parsed_rows.append(parsed)

    has_vpn = any("VPN" in row.transports for row in parsed_rows)
    if has_vpn:
        vpn: bool | None = True
    elif not all_rows_supported or not section_closed_by_header:
        vpn = None
    else:
        vpn = False

    if default_is_none:
        return ConnectivityReading(
            default_transport="NONE",
            vpn=vpn,
            dns_servers=None,
            private_dns_active=None,
        )

    if default_id is None:
        return ConnectivityReading(vpn=vpn)

    matching_default = [row for row in parsed_rows if row.network_id == default_id]
    if len(matching_default) != 1:
        return ConnectivityReading(vpn=vpn)

    default_row = matching_default[0]
    return ConnectivityReading(
        default_transport=_select_default_transport(default_row.transports),
        vpn=vpn,
        dns_servers=default_row.dns_servers,
        private_dns_active=default_row.private_dns_active,
        internet_status=default_row.internet_status,
    )


def _unescape_quoted_ssid(raw: str) -> str:
    """Снимает экранирование кавычек и обратного слеша внутри имени сети."""
    return raw.replace('\\"', '"').replace("\\\\", "\\")


def parse_wifi_status(text: str) -> tuple[bool | None, str | None]:
    """Разбирает статус Wi-Fi и безопасное печатное имя сети без BSSID/ключей."""
    if not isinstance(text, str) or not text or len(text) > MAX_INPUT_CHARS:
        return (None, None)

    connected_ssids: list[str] = []
    disconnected_seen = False

    for raw_line in text.splitlines():
        if len(raw_line) > MAX_LINE_CHARS:
            return (None, None)
        line = raw_line.strip()
        if not line:
            continue
        conn_match = _WIFI_CONNECTED_RE.match(line)
        if conn_match is not None:
            connected_ssids.append(_unescape_quoted_ssid(conn_match.group(1)))
            continue
        if line in {"Wifi is connected to <unknown ssid>", "Wifi is connected to <redacted>"}:
            connected_ssids.append("")
        elif _WIFI_DISCONNECTED_RE.match(line) is not None:
            disconnected_seen = True

    if connected_ssids and disconnected_seen:
        return (None, None)
    if disconnected_seen:
        return (False, None)
    if not connected_ssids:
        return (None, None)
    if len(connected_ssids) > 1:
        # Неоднозначность при нескольких одновременных подключениях.
        return (True, None)

    ssid = connected_ssids[0]
    if ssid.lower() in REDACTED_SSIDS:
        return (True, None)
    if not ssid.isprintable() or len(ssid) > MAX_SSID_LEN:
        return (True, None)
    return (True, ssid)
