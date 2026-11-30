"""Joint input ownership for local Desktop processes."""

from collections.abc import Callable
from contextlib import ExitStack, contextmanager
from hashlib import sha256
from subprocess import Popen
from threading import Lock, Thread

from desktop.file_lock import ReadinessBusyError, claim_file_lock
from desktop.input_journal import InputJournal
from desktop.link_storage import get_default_storage_dir


MAX_INPUT_OWNERS = 20


class DeviceInputBusyError(RuntimeError):
    """The device already has an input owner or the input budget is exhausted."""


def device_input_journal() -> InputJournal:
    return InputJournal(get_default_storage_dir() / "device-input")


@contextmanager
def claim_device_input(serial: str, *, reconcile_action: str | None = None):
    journal = device_input_journal()
    directory = journal.directory
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    identity = sha256(serial.encode("utf-8")).hexdigest()
    with ExitStack() as stack:
        try:
            stack.enter_context(claim_file_lock(directory / f"usb-{identity}.lock"))
        except ReadinessBusyError as exc:
            raise DeviceInputBusyError("Телефон уже управляется другим действием.") from exc

        for slot in range(MAX_INPUT_OWNERS):
            try:
                stack.enter_context(claim_file_lock(directory / f"slot-{slot}.lock"))
            except ReadinessBusyError:
                continue
            break
        else:
            raise DeviceInputBusyError("Достигнут предел одновременного управления телефонами.")
        journal.require_clear(serial, reconcile_action=reconcile_action)
        yield journal

def retain_device_input(process: Popen, owner: ExitStack) -> Callable[[], None]:
    release_lock = Lock()

    def release() -> None:
        with release_lock:
            owner.close()

    def wait() -> None:
        process.wait()
        release()

    thread = Thread(target=wait, name="DeviceInputOwner", daemon=True)
    try:
        thread.start()
    except RuntimeError:
        # Keep the lease until this process has stopped even if a watcher cannot start.
        with owner:
            if process.poll() is None:
                process.kill()
            process.wait()
        raise
    return release
