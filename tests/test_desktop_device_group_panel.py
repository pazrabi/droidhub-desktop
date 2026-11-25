import tkinter as tk
from unittest.mock import Mock, patch

import pytest

from desktop.device_group_panel import DeviceGroupPanel
from desktop.device_groups import DeviceGroupStore


def test_panel_saves_applies_and_confirms_delete(tmp_path):
    try:
        root = tk.Tk()
    except tk.TclError:
        pytest.skip("Графический дисплей недоступен")
    root.withdraw()
    path = tmp_path / "groups.json"
    select = Mock()
    panel = DeviceGroupPanel(root, store=DeviceGroupStore(path),
                             get_selected=lambda: ["usb-test"], select_serials=select)
    try:
        with patch("desktop.device_group_panel.simpledialog.askstring", return_value="  Смена  "):
            panel._save()
        assert DeviceGroupStore(path).list_groups() == {"Смена": ("usb-test",)}
        assert panel._combobox.get() == "Смена"
        select.assert_not_called()

        panel._select.invoke()
        select.assert_called_once_with(("usb-test",))

        with patch("desktop.device_group_panel.messagebox.askyesno", side_effect=[False, True]):
            panel._delete.invoke()
            assert DeviceGroupStore(path).list_groups()
            panel._delete.invoke()
        assert DeviceGroupStore(path).list_groups() == {}
        assert panel._select.instate(["disabled"])
    finally:
        root.destroy()
