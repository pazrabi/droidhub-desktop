"""Bounded Android UI snapshots and primitives for device scenarios."""

from collections.abc import Callable
from contextlib import contextmanager
from dataclasses import dataclass
import re
from time import monotonic, sleep
from uuid import uuid4
from xml.etree import ElementTree


class AndroidUIError(RuntimeError):
    """The current screen could not be read or verified."""


@dataclass(frozen=True)
class UINode:
    resource_id: str
    text: str
    content_desc: str
    package: str
    bounds: tuple[int, int, int, int] | None

    @property
    def center(self) -> tuple[int, int] | None:
        if self.bounds is None:
            return None
        left, top, right, bottom = self.bounds
        return (left + right) // 2, (top + bottom) // 2


@dataclass(frozen=True)
class UITree:
    nodes: tuple[UINode, ...]

    def find(self, *, resource_id=None, text=None, content_desc=None, package=None) -> UINode | None:
        return next((node for node in self.nodes if (
            (resource_id is None or node.resource_id == resource_id)
            and (text is None or node.text == text)
            and (content_desc is None or node.content_desc == content_desc)
            and (package is None or node.package == package)
        )), None)


def parse_ui_tree(xml: str) -> UITree:
    if len(xml) > 2_000_000 or '<!' in xml:
        raise AndroidUIError('Некорректный размер или формат дерева Android.')
    try:
        root = ElementTree.fromstring(xml)
    except ElementTree.ParseError:
        raise AndroidUIError('Android вернул некорректное дерево экрана.') from None
    if root.tag != 'hierarchy':
        raise AndroidUIError('Android вернул неизвестный формат дерева экрана.')
    nodes = []
    for element in root.iter('node'):
        get = element.attrib.get
        match = re.fullmatch(r'\[(\d{1,8}),(\d{1,8})\]\[(\d{1,8}),(\d{1,8})\]', get('bounds', ''))
        bounds = tuple(map(int, match.groups())) if match else None
        if bounds and (bounds[2] <= bounds[0] or bounds[3] <= bounds[1]):
            bounds = None
        nodes.append(UINode(get('resource-id', ''), get('text', ''), get('content-desc', ''), get('package', ''), bounds))
    return UITree(tuple(nodes))


# The caller supplies a serial-bound shell and owns any input permissions and journal.
Shell = Callable[[list[str], float], str]


def dump_ui(shell: Shell, *, timeout: float = 10.0) -> UITree:
    deadline = monotonic() + timeout
    remote = f'/data/local/tmp/droidhub-ui-{uuid4().hex}.xml'
    try:
        shell(['uiautomator', 'dump', remote], max(0.01, deadline - monotonic()))
        if monotonic() >= deadline:
            raise AndroidUIError('Истекло время чтения дерева Android.')
        return parse_ui_tree(shell(['cat', remote], max(0.01, deadline - monotonic())))
    finally:
        try:
            shell(['rm', '-f', remote], 1.0)
        except AndroidUIError:
            pass


def wait_for_screen(shell: Shell, predicate: Callable[[UITree], bool], *, timeout: float = 12.0,
                    cancelled: Callable[[], bool] = lambda: False) -> UITree:
    deadline = monotonic() + timeout
    while not cancelled():
        remaining = deadline - monotonic()
        if remaining <= 0:
            break
        try:
            tree = dump_ui(shell, timeout=min(remaining, 7.0))
        except AndroidUIError:
            pass
        else:
            if not cancelled() and monotonic() <= deadline and predicate(tree):
                return tree
        sleep(max(0, min(0.2, deadline - monotonic())))
    raise AndroidUIError('Нужный экран Android не появился или ожидание отменено.')


def wait_for_element(shell: Shell, *, timeout: float = 12.0,
                     cancelled: Callable[[], bool] = lambda: False, **selector) -> UINode:
    tree = wait_for_screen(shell, lambda tree: tree.find(**selector) is not None,
                           timeout=timeout, cancelled=cancelled)
    return tree.find(**selector)


def dismiss_popup(tree: UITree, *, package: str, resource_id: str, labels: frozenset[str],
                  tap: Callable[[int, int], None]) -> bool:
    node = tree.find(package=package, resource_id=resource_id)
    if node is None or node.center is None or node.text.strip().casefold() not in labels:
        return False
    tap(*node.center)
    return True


def request_unlock(wake_key: Callable[[str], None], dismiss_keyguard: Callable[[], None]) -> None:
    """Wake the screen and let Android dismiss the lock or request credentials."""
    wake_key('KEYCODE_WAKEUP')
    dismiss_keyguard()


@contextmanager
def screenshot_on_error(capture: Callable[[], bytes], retain: Callable[[bytes], None]):
    """Capture a failure frame only at the caller's explicit request."""
    try:
        yield
    except Exception:
        try:
            retain(capture())
        except Exception:
            # Keep the original scenario error even when the device has disappeared.
            pass
        raise
