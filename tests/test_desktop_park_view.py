"""Тесты для компонента «Парк» (ParkView)."""

from __future__ import annotations

import tkinter as tk
from unittest.mock import MagicMock

import pytest

from desktop.park_view import DeviceRow, ParkView, is_needs_attention


def can_init_tk() -> bool:
    """Проверяет возможность создания реального Tk окна."""
    try:
        root = tk.Tk()
        root.destroy()
        return True
    except Exception:
        return False


@pytest.fixture
def tk_root():
    """Фикстура Tk корня для тестов интерфейса."""
    if not can_init_tk():
        pytest.skip("Графический дисплей недоступен в текущей среде")
    root = tk.Tk()
    root.withdraw()
    yield root
    try:
        root.destroy()
    except Exception:
        pass


class TestDeviceRow:
    """Тесты структуры данных DeviceRow и распознавания статусов."""

    def test_from_dataclass(self) -> None:
        row = DeviceRow(device_id="d1", name="Phone 1", model="M1", status="Готов · USB", battery=80)
        parsed = DeviceRow.from_raw(row)
        assert parsed is row
        assert parsed.device_id == "d1"
        assert parsed.name == "Phone 1"

    def test_from_dict(self) -> None:
        data = {
            "device_id": "d2",
            "name": "Phone 2",
            "model": "M2",
            "status": "Требуется действие",
            "battery": 15,
            "last_seen": "12:00:00",
        }
        parsed = DeviceRow.from_raw(data)
        assert parsed.device_id == "d2"
        assert parsed.name == "Phone 2"
        assert parsed.battery == 15
        assert parsed.status == "Требуется действие"
        assert parsed.last_seen == "12:00:00"

    def test_from_invalid_type_raises(self) -> None:
        with pytest.raises(TypeError):
            DeviceRow.from_raw("invalid_row_string")

    def test_is_needs_attention(self) -> None:
        ready = DeviceRow(device_id="d1", status="Готов · USB", battery=80)
        assert not is_needs_attention(ready)

        offline = DeviceRow(device_id="d2", status="Нет связи", battery=80)
        assert is_needs_attention(offline)

        unauthorized = DeviceRow(device_id="d3", status="Требуется подтверждение", battery=80)
        assert is_needs_attention(unauthorized)

        low_battery = DeviceRow(device_id="d4", status="Готов · USB", battery=18)
        assert is_needs_attention(low_battery)


class TestParkView:
    """Тесты компонента ParkView: выбор, фильтрация, отключение и обратные вызовы."""

    def test_initial_empty_state(self, tk_root: tk.Tk) -> None:
        park = ParkView(tk_root)
        park.pack()

        assert park.all_devices() == []
        assert park.visible_devices() == []
        assert park.selected_device_ids() == []
        assert park.visible_selected_device_ids() == []
        assert "Нет подключенных устройств" in park._empty_label.cget("text")

    def test_set_devices_and_display(self, tk_root: tk.Tk) -> None:
        park = ParkView(tk_root)
        park.pack()

        devices = [
            {"device_id": "dev_01", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
            {"device_id": "dev_02", "name": "A-02", "model": "2201117TY", "status": "Готов · USB", "battery": 63},
        ]
        park.set_devices(devices)

        assert len(park.all_devices()) == 2
        assert len(park.visible_devices()) == 2
        assert park.get_device("dev_01") is not None
        assert park.get_device("dev_02") is not None

        # Проверка элементов в Treeview
        items = park.tree.get_children()
        assert set(items) == {"dev_01", "dev_02"}
        val1 = park.tree.item("dev_01", "values")
        assert "A-01 (RMX3690)" in val1[1]
        assert "Готов · USB" in val1[2]
        assert "86%" in val1[3]

    def test_selection_single_and_multiple(self, tk_root: tk.Tk) -> None:
        park = ParkView(tk_root)
        park.pack()
        park.set_devices([
            {"device_id": "dev_01", "name": "A-01"},
            {"device_id": "dev_02", "name": "A-02"},
        ])

        # Выбираем одно устройство
        park.select_device("dev_01", True)
        assert park.selected_device_ids() == ["dev_01"]
        assert "Выбрано 1 (скрыто 0)" in park._selection_counter_label.cget("text")

        # Переключаем второе устройство
        park.toggle_selection("dev_02")
        assert set(park.selected_device_ids()) == {"dev_01", "dev_02"}
        assert "Выбрано 2 (скрыто 0)" in park._selection_counter_label.cget("text")

        # Снимаем выбор
        park.deselect_all()
        assert park.selected_device_ids() == []
        assert "Выбрано 0 (скрыто 0)" in park._selection_counter_label.cget("text")

        # Выбрать все видимые
        park.select_all_visible()
        assert set(park.selected_device_ids()) == {"dev_01", "dev_02"}

    def test_filter_attention(self, tk_root: tk.Tk) -> None:
        park = ParkView(tk_root)
        park.pack()
        park.set_devices([
            {"device_id": "dev_ok", "name": "A-01", "status": "Готов · USB", "battery": 90},
            {"device_id": "dev_att", "name": "A-02", "status": "Нет связи", "battery": 63},
            {"device_id": "dev_low", "name": "A-03", "status": "Готов · USB", "battery": 10},
        ])

        assert len(park.visible_devices()) == 3

        # Включаем фильтр «Требуют внимания»
        park.set_filter_mode(ParkView.FILTER_ATTENTION)

        vis_ids = {d.device_id for d in park.visible_devices()}
        assert vis_ids == {"dev_att", "dev_low"}

        # Возвращаем режим «Все»
        park.set_filter_mode(ParkView.FILTER_ALL)
        assert len(park.visible_devices()) == 3

    def test_search_filter(self, tk_root: tk.Tk) -> None:
        park = ParkView(tk_root)
        park.pack()
        park.set_devices([
            {"device_id": "d1", "name": "Alpha", "model": "RMX3690"},
            {"device_id": "d2", "name": "Beta", "model": "2201117TY"},
        ])

        # Поиск по имени
        park.set_search_query("alph")
        assert [d.device_id for d in park.visible_devices()] == ["d1"]

        # Поиск по модели
        park.set_search_query("2201117")
        assert [d.device_id for d in park.visible_devices()] == ["d2"]

        # Поиск без совпадений
        park.set_search_query("nonexistent")
        assert park.visible_devices() == []
        assert "Нет совпадений по фильтру" in park._empty_label.cget("text")

        # Очистка поиска
        park.set_search_query("")
        assert len(park.visible_devices()) == 2

    def test_hidden_selection_counter(self, tk_root: tk.Tk) -> None:
        """Проверяет явное отображение скрытых фильтром отметок."""
        park = ParkView(tk_root)
        park.pack()
        park.set_devices([
            {"device_id": "d1", "name": "A-01", "status": "Готов · USB"},
            {"device_id": "d2", "name": "A-02", "status": "Нет связи"},
        ])

        # Отмечаем оба
        park.select_device("d1", True)
        park.select_device("d2", True)
        assert "Выбрано 2 (скрыто 0)" in park._selection_counter_label.cget("text")

        # Фильтруем только «Требуют внимания» (виден только d2)
        park.set_filter_mode(ParkView.FILTER_ATTENTION)

        # d1 скрыт, но выбран
        assert set(park.selected_device_ids()) == {"d1", "d2"}
        assert park.visible_selected_device_ids() == ["d2"]
        assert "Выбрано 1 (скрыто 1)" in park._selection_counter_label.cget("text")

    def test_run_script_passes_only_visible_selected_targets(self, tk_root: tk.Tk) -> None:
        """При запуске сценария передаются только видимые выбранные цели."""
        mock_run = MagicMock()
        park = ParkView(tk_root, on_run_script=mock_run)
        park.pack()
        park.set_devices([
            {"device_id": "d1", "name": "A-01", "status": "Готов · USB"},
            {"device_id": "d2", "name": "A-02", "status": "Нет связи"},
        ])

        # Выбираем оба устройства
        park.select_device("d1", True)
        park.select_device("d2", True)

        # Ограничиваем видимость поиском только d1
        park.set_search_query("A-01")

        # Запускаем сценарий
        park.run_script_for_selected()

        # В обработчик должен прийти только видимый d1
        mock_run.assert_called_once_with(["d1"])

    def test_disconnect_retention_and_status(self, tk_root: tk.Tk) -> None:
        """При отключении телефона строка сохраняется со статусом 'Нет связи'."""
        park = ParkView(tk_root)
        park.pack()

        # Первичное подключение двух устройств
        park.set_devices([
            {"device_id": "d1", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
            {"device_id": "d2", "name": "A-02", "model": "2201117TY", "status": "Готов · USB", "battery": 63},
        ])
        park.select_device("d2", True)

        assert park.get_device("d2").status == "Готов · USB"
        assert "d2" in park.selected_device_ids()

        # Имитация отключения d2: во входящем списке только d1
        park.set_devices([
            {"device_id": "d1", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
        ])

        # Строка d2 сохранилась!
        assert len(park.all_devices()) == 2
        d2 = park.get_device("d2")
        assert d2 is not None
        assert d2.status == "Нет связи"
        assert d2.last_seen is not None
        # Отметка выбора d2 сохранилась
        assert "d2" in park.selected_device_ids()

        val = park.tree.item("d2", "values")
        assert "Нет связи" in val[2]
        assert "63% (устар.)" in val[3]

        # Повторное подключение d2: обновляет статус обратно
        park.set_devices([
            {"device_id": "d1", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
            {"device_id": "d2", "name": "A-02", "model": "2201117TY", "status": "Готов · USB", "battery": 64},
        ])

        assert park.get_device("d2").status == "Готов · USB"
        assert park.get_device("d2").battery == 64
        assert "d2" in park.selected_device_ids()

    def test_open_screen_callback(self, tk_root: tk.Tk) -> None:
        mock_open = MagicMock()
        park = ParkView(tk_root, on_open_screen=mock_open)
        park.pack()
        park.set_devices([
            {"device_id": "d1", "name": "A-01"},
        ])

        # Фокусируем строку и вызываем открытие экрана
        park.tree.focus("d1")
        park.open_focused_screen()
        mock_open.assert_called_once_with("d1")

    def test_keyboard_space_and_return(self, tk_root: tk.Tk) -> None:
        mock_open = MagicMock()
        park = ParkView(tk_root, on_open_screen=mock_open)
        park.pack()
        park.set_devices([
            {"device_id": "d1", "name": "A-01"},
        ])

        park.tree.focus("d1")

        # Пробел переключает выбор
        park._on_tree_space(None)
        assert park.selected_device_ids() == ["d1"]

        park._on_tree_space(None)
        assert park.selected_device_ids() == []

        # Return открывает экран
        park._on_tree_return(None)
        mock_open.assert_called_once_with("d1")
