import tkinter as tk
from unittest.mock import patch

import pytest

from desktop.gateway_lab_dialog import GatewayLabDialog


@pytest.fixture
def lab():
    try:
        root = tk.Tk()
    except tk.TclError as exc:
        pytest.skip(f"Графическая сессия Tk недоступна: {exc}")
    root.withdraw()
    dialog = GatewayLabDialog(root)
    try:
        yield dialog
    finally:
        root.destroy()


def _select(lab, serial):
    lab._phones.selection_set(serial)
    lab._select_phone()


def _bind(lab, index, client=None):
    _select(lab, f"LAB-{index:02}")
    lab._client.set(client or f"CLIENT-{index:02}")
    lab._bind_selected()


@pytest.mark.parametrize("count", [1, 2, 20])
def test_lab_rehearsal_blocks_only_confirmed_client_and_restores(lab, count):
    lab._size.set(str(count))
    lab._reset_lab()
    assert len(lab._phones.get_children()) == count
    assert lab._block.instate(["disabled"])
    for index in range(1, count + 1):
        _bind(lab, index)
    lab._generate()
    assert lab._gateway.get_telemetry("LAB-01").counters.total_bytes == 840

    _select(lab, "LAB-01")
    with patch("desktop.gateway_lab_dialog.messagebox.askyesno", return_value=False):
        lab._block.invoke()
    assert lab._gateway.get_policy("LAB-01").allow_internet

    with patch("desktop.gateway_lab_dialog.messagebox.askyesno", return_value=True):
        lab._block.invoke()
        lab._generate()
        assert lab._phones.set("LAB-01", "policy") == "Заблокирован"
        assert lab._gateway.get_telemetry("LAB-01").counters.total_bytes == 840
        if count > 1:
            assert lab._gateway.get_telemetry("LAB-02").counters.total_bytes == 1680
        lab._resume.invoke()
    lab._generate()
    assert lab._phones.set("LAB-01", "policy") == "Доступен"
    assert lab._gateway.get_telemetry("LAB-01").counters.total_bytes == 1680


def test_lab_reports_stale_and_off_network_and_requires_fresh_binding(lab):
    _bind(lab, 1)
    lab._generate()
    _bind(lab, 2, "CLIENT-01")
    assert "с другим телефоном" in lab._status.cget("text")
    assert lab._phones.set("LAB-02", "policy") == "Без привязки"
    _select(lab, "LAB-01")
    lab._advance()
    assert lab._phones.set("LAB-01", "policy") == "Не подтверждено"
    assert lab._block.instate(["disabled"])
    assert "Устарели" in lab._telemetry.cget("text")
    assert "31 с назад" in lab._status.cget("text")
    assert "600 Б" in lab._telemetry.cget("text")

    lab._bind_selected()
    assert lab._block.instate(["!disabled"])
    lab._leave()
    assert "вне авторизованной сети" in lab._status.cget("text")
    assert lab._block.instate(["disabled"])


def test_restart_preserves_last_snapshot_until_revalidation(lab):
    _bind(lab, 1)
    lab._generate()
    with patch("desktop.gateway_lab_dialog.messagebox.askyesno", return_value=True):
        lab._block.invoke()
    old_version = int(lab._phones.set("LAB-01", "version"))
    lab._restart_gateway()
    assert lab._resume.instate(["disabled"])
    assert "перезапуска шлюза" in lab._status.cget("text")
    assert "600 Б" in lab._telemetry.cget("text")

    lab._bind_selected()
    assert lab._resume.instate(["!disabled"])
    assert int(lab._phones.set("LAB-01", "version")) > old_version
    assert "поколение 2" in lab._telemetry.cget("text")
    assert "600 Б" not in lab._telemetry.cget("text")
