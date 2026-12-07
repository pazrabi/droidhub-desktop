"""Тесты для сетки предварительного просмотра экранов USB-устройств PreviewGrid."""

from __future__ import annotations

import struct
import tkinter as tk
from tkinter import ttk
from typing import Callable, Sequence
from unittest.mock import MagicMock
import zlib

import pytest

from desktop import theme
from desktop.adb_client import DeviceInfo
from desktop.preview_grid import (
    CARD_SLOT_WIDTH,
    PREVIEW_HEIGHT,
    PREVIEW_WIDTH,
    PreviewCard,
    PreviewGrid,
)


def can_init_tk() -> bool:
    """Проверяет возможность создания реального Tk окна в текущем окружении."""
    try:
        root = tk.Tk()
        root.destroy()
        return True
    except Exception:
        return False


@pytest.fixture
def tk_root():
    """Фикстура Tk корня для сред с дисплеем."""
    if not can_init_tk():
        pytest.skip("Графический дисплей недоступен в текущей среде (headless)")
    root = tk.Tk()
    root.withdraw()
    yield root
    try:
        root.destroy()
    except Exception:
        pass


def make_png(w: int = 100, h: int = 200, r: int = 0, g: int = 200, b: int = 100) -> bytes:
    """Генерирует валидный PNG байтовый массив без Pillow."""
    row = b"\x00" + bytes([r, g, b]) * w

    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(row * h))
        + chunk(b"IEND", b"")
    )


def make_device(
    serial: str = "USB_DEV_1",
    is_ready: bool = True,
    state: str = "device",
    model: str = "Pixel 8a",
    is_network: bool = False,
    connection_type: str = "USB",
) -> DeviceInfo:
    """Создает объект DeviceInfo для тестирования."""
    return DeviceInfo(
        serial=serial,
        state=state,
        state_display="Готов к работе" if is_ready else "Не авторизован",
        is_network=is_network,
        connection_type=connection_type,
        is_ready=is_ready,
        model=model,
    )


# ============================================================================
# Тесты контракта и логики, работающие даже без GUI (или с GUI)
# ============================================================================


def test_preview_grid_requires_callable_callback():
    """PreviewGrid требует передачу вызываемого open_devices."""
    with pytest.raises(TypeError, match="open_devices must be callable"):
        PreviewGrid(None, open_devices=None)  # type: ignore

    with pytest.raises(TypeError, match="open_devices must be callable"):
        PreviewGrid(None, open_devices="not_callable")  # type: ignore


def test_is_usb_device_filtering_rules():
    """Проверка статического метода _is_usb_device на отсев сетевых устройств."""
    usb_dev = make_device("SERIAL123", is_network=False, connection_type="USB")
    assert PreviewGrid._is_usb_device(usb_dev) is True

    net_flag_dev = make_device("SERIAL123", is_network=True, connection_type="USB")
    assert PreviewGrid._is_usb_device(net_flag_dev) is False

    net_serial_dev = make_device("192.168.1.50:5555", is_network=False, connection_type="USB")
    assert PreviewGrid._is_usb_device(net_serial_dev) is False

    net_conn_dev = make_device("SERIAL123", is_network=False, connection_type="Сетевое (ADB TCP/IP)")
    assert PreviewGrid._is_usb_device(net_conn_dev) is False


# ============================================================================
# GUI тесты с tk_root
# ============================================================================


def test_initialization_and_empty_state(tk_root):
    """Инициализация PreviewGrid и отображение пустого состояния."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))
    grid.pack(fill=tk.BOTH, expand=True)

    assert grid.selected_serials() == []
    assert grid._usb_devices == []
    assert len(grid._cards) == 0

    # Проверяем наличие кнопки и списка
    assert grid._open_btn.cget("text") == "Открыть экраны"
    assert grid._left_pane.winfo_children()[0].cget("text") == "Устройства"


def test_set_devices_filters_network_and_duplicates(tk_root):
    """set_devices фильтрует сетевые устройства и дубликаты serial."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))

    dev1 = make_device("USB_1", is_ready=True, model="Pixel 8a")
    dev2 = make_device("USB_2", is_ready=False, state="unauthorized", model="Galaxy S23")
    net1 = make_device("192.168.0.10:5555", is_network=True)
    dup1 = make_device("USB_1", is_ready=True, model="Duplicate")

    grid.set_devices([dev1, net1, dev2, dup1])

    assert len(grid._usb_devices) == 2
    serials = [d.serial for d in grid._usb_devices]
    assert serials == ["USB_1", "USB_2"]
    assert "USB_1" in grid._cards
    assert "USB_2" in grid._cards
    assert "192.168.0.10:5555" not in grid._cards


def test_selection_and_selected_serials(tk_root):
    """Выбор устройств через чекбоксы и метод selected_serials()."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1")
    dev2 = make_device("USB_2")
    grid.set_devices([dev1, dev2])

    assert grid.selected_serials() == []

    # Переключаем выбор
    grid._toggle_selection("USB_1")
    assert grid.selected_serials() == ["USB_1"]
    assert grid._cards["USB_1"].is_selected is True
    assert grid._cards["USB_2"].is_selected is False

    grid._toggle_selection("USB_2")
    assert grid.selected_serials() == ["USB_1", "USB_2"]

    grid._toggle_selection("USB_1")
    assert grid.selected_serials() == ["USB_2"]


def test_selection_preserved_on_device_update(tk_root):
    """Выбор сохраняется при обновлении того же снимка устройств."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1")
    dev2 = make_device("USB_2")
    grid.set_devices([dev1, dev2])

    grid._toggle_selection("USB_1")
    assert grid.selected_serials() == ["USB_1"]

    # Обновление с теми же устройствами
    grid.set_devices([dev1, dev2])
    assert grid.selected_serials() == ["USB_1"]
    assert grid._cards["USB_1"].is_selected is True

    # Устройство USB_1 отключилось
    grid.set_devices([dev2])
    assert grid.selected_serials() == []
    assert "USB_1" not in grid._cards


def test_open_selected_callback_only_ready_devices(tk_root):
    """Кнопка «Открыть выбранные» вызывает callback только с готовыми USB serial."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))

    dev_ready = make_device("USB_READY", is_ready=True, state="device")
    dev_unauth = make_device("USB_UNAUTH", is_ready=False, state="unauthorized")
    grid.set_devices([dev_ready, dev_unauth])

    # Выбираем оба устройства
    grid._toggle_selection("USB_READY")
    grid._toggle_selection("USB_UNAUTH")
    assert grid.selected_serials() == ["USB_READY", "USB_UNAUTH"]

    # Нажимаем кнопку «Открыть выбранные»
    grid._open_btn.invoke()
    assert len(opened) == 1
    assert opened[0] == ["USB_READY"]


def test_card_double_click_opens_only_ready_phone(tk_root):
    """Двойной клик по карточке открывает только готовый телефон."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))

    dev_ready = make_device("READY_PHONE", is_ready=True)
    dev_offline = make_device("OFFLINE_PHONE", is_ready=False, state="offline")
    grid.set_devices([dev_ready, dev_offline])

    # Двойной клик по готовому телефону
    grid._on_card_double_click("READY_PHONE")
    assert opened == [["READY_PHONE"]]

    # Двойной клик по неготовому телефону -> не вызывает callback
    opened.clear()
    grid._on_card_double_click("OFFLINE_PHONE")
    assert opened == []


def test_set_preview_and_preservation(tk_root):
    """Установка кадра и его сохранение при обновлении списка устройств."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])

    png_data = make_png(100, 200, 0, 255, 0)
    grid.set_preview("USB_1", png_data)

    card = grid._cards["USB_1"]
    assert card._photo_ref is not None
    assert grid._previews.get("USB_1") is not None

    # Повторный вызов set_devices с готовым устройством сохраняет кадр
    grid.set_devices([dev1])
    assert card._photo_ref is not None
    assert grid._previews.get("USB_1") is not None


def test_frame_removed_on_loss_of_readiness(tk_root):
    """Кадр удаляется при потере готовности устройства, а при возврате готовности отображается 'Нет кадра'."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev_ready = make_device("USB_1", is_ready=True, state="device")
    grid.set_devices([dev_ready])

    png_data = make_png(100, 200)
    grid.set_preview("USB_1", png_data)
    assert grid._previews.get("USB_1") is not None

    # Устройство потеряло готовность (unauthorized)
    dev_unready = make_device("USB_1", is_ready=False, state="unauthorized")
    grid.set_devices([dev_unready])

    assert grid._previews.get("USB_1") is None
    assert grid._cards["USB_1"]._photo_ref is None
    assert grid._cards["USB_1"]._preview_label.cget("text") == grid._cards["USB_1"].unauthorized_text
    assert grid._cards["USB_1"]._header.status_label.cget("text") == "● Нет допуска"

    # Переход в offline
    dev_offline = make_device("USB_1", is_ready=False, state="offline")
    grid.set_devices([dev_offline])
    assert grid._cards["USB_1"]._preview_label.cget("text") == "Не готов"

    # Обратный переход: устройство снова готово, но нового кадра еще нет
    dev_ready_again = make_device("USB_1", is_ready=True, state="device")
    grid.set_devices([dev_ready_again])

    assert grid._previews.get("USB_1") is None
    assert grid._cards["USB_1"]._photo_ref is None
    assert grid._cards["USB_1"]._preview_label.cget("text") == "Нет кадра"


def test_card_unready_to_ready_without_frame_switches_to_no_frame(tk_root):
    """Если устройство подключается неготовым, а затем становится готовым без кадра, текст меняется на 'Нет кадра'."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev_unready = make_device("USB_1", is_ready=False, state="offline")
    grid.set_devices([dev_unready])
    assert grid._cards["USB_1"]._preview_label.cget("text") == "Не готов"

    dev_ready = make_device("USB_1", is_ready=True, state="device")
    grid.set_devices([dev_ready])
    assert grid._cards["USB_1"]._photo_ref is None
    assert grid._cards["USB_1"]._preview_label.cget("text") == "Нет кадра"

    # Неавторизованное устройство отображает инструкцию, а при переходе в готовность - 'Нет кадра'
    dev_unauth = make_device("USB_1", is_ready=False, state="unauthorized")
    grid.set_devices([dev_unauth])
    assert grid._cards["USB_1"]._preview_label.cget("text") == grid._cards["USB_1"].unauthorized_text
    grid.set_devices([dev_ready])
    assert grid._cards["USB_1"]._preview_label.cget("text") == "Нет кадра"


def test_frame_removed_on_disappearance(tk_root):
    """Кадр и карточка удаляются при исчезновении устройства."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])
    grid.set_preview("USB_1", make_png(100, 200))
    assert "USB_1" in grid._previews

    # Устройство отключилось
    grid.set_devices([])
    assert "USB_1" not in grid._previews
    assert "USB_1" not in grid._cards


def test_set_preview_none_or_invalid_data(tk_root):
    """set_preview с None или невалидными данными очищает кадр без ошибок."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])

    grid.set_preview("USB_1", make_png(100, 200))
    assert grid._previews.get("USB_1") is not None

    # None очищает кадр
    grid.set_preview("USB_1", None)
    assert grid._previews.get("USB_1") is None
    assert grid._cards["USB_1"]._photo_ref is None

    # Невалидные байты не вызывают исключение
    grid.set_preview("USB_1", b"invalid_bytes_not_png")
    assert grid._previews.get("USB_1") is None
    assert grid._cards["USB_1"]._photo_ref is None


def test_aspect_fit_and_fixed_portrait_space(tk_root):
    """Фиксированное портретное место 132x270 и aspect fit для разных ориентаций."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)
    grid.pack()

    dev1 = make_device("PORTRAIT_DEV", is_ready=True)
    dev2 = make_device("LANDSCAPE_DEV", is_ready=True)
    grid.set_devices([dev1, dev2])

    card1 = grid._cards["PORTRAIT_DEV"]
    card2 = grid._cards["LANDSCAPE_DEV"]

    # Проверяем фиксированный размер контейнера предпросмотра
    assert card1._preview_frame.cget("width") == PREVIEW_WIDTH
    assert card1._preview_frame.cget("height") == PREVIEW_HEIGHT
    assert card2._preview_frame.cget("width") == PREVIEW_WIDTH
    assert card2._preview_frame.cget("height") == PREVIEW_HEIGHT

    # Портретный кадр
    portrait_png = make_png(100, 200)
    grid.set_preview("PORTRAIT_DEV", portrait_png)
    assert card1._photo_ref.width() == 100
    assert card1._photo_ref.height() == 200

    # Альбомный кадр (landscape)
    landscape_png = make_png(132, 66)
    grid.set_preview("LANDSCAPE_DEV", landscape_png)
    assert card2._photo_ref.width() == 132
    assert card2._photo_ref.height() == 66

    # Кадр большого размера (превышающий 132x270) автоматически масштабируется subsample
    huge_png = make_png(264, 540)
    grid.set_preview("PORTRAIT_DEV", huge_png)
    assert card1._photo_ref.width() <= PREVIEW_WIDTH
    assert card1._photo_ref.height() <= PREVIEW_HEIGHT


def test_adaptive_grid_columns(tk_root):
    """Ширина адаптирует количество колонок в сетке."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    devs = [make_device(f"USB_{i}") for i in range(6)]
    grid.set_devices(devs)

    # Симулируем событие изменения ширины холста
    class FakeEvent:
        def __init__(self, w):
            self.width = w

    grid._on_canvas_configure(FakeEvent(200))
    assert grid._columns == 1

    grid._on_canvas_configure(FakeEvent(350))
    assert grid._columns == 2

    grid._on_canvas_configure(FakeEvent(520))
    assert grid._columns == 3


def test_card_widget_reuse_avoid_recreation(tk_root):
    """Карточки не пересоздаются при каждом обновлении списка устройств."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", model="Model A")
    grid.set_devices([dev1])
    initial_card = grid._cards["USB_1"]

    # Обновление свойств того же устройства
    dev1_updated = make_device("USB_1", model="Model B")
    grid.set_devices([dev1_updated])

    # Ссылка на экземпляр виджета карточки сохранилась
    assert grid._cards["USB_1"] is initial_card
    assert initial_card._name_label.cget("text") == "Model B"


def test_keyboard_navigation_support(tk_root):
    """Поддержка клавиатуры через список устройств (Space, Return) и кнопку."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))

    dev1 = make_device("USB_1", is_ready=True)
    dev2 = make_device("USB_2", is_ready=True)
    dev3 = make_device("USB_3", is_ready=True)
    grid.set_devices([dev1, dev2, dev3])

    # Выбираем второй элемент в listbox (индекс 1)
    grid._listbox.selection_set(1)
    grid._listbox.activate(1)
    assert grid._listbox.index(tk.ACTIVE) == 1

    # Нажатие Space переключает чекбокс и сохраняет активный курсор (ACTIVE == 1)
    grid._on_listbox_space()
    assert grid.selected_serials() == ["USB_2"]
    assert grid._listbox.index(tk.ACTIVE) == 1

    grid._on_listbox_space()
    assert grid.selected_serials() == []
    assert grid._listbox.index(tk.ACTIVE) == 1

    # Нажатие Return открывает готовое устройство
    grid._on_listbox_return()
    assert opened == [["USB_2"]]

    # Нажатие Return на кнопке «Открыть выбранные»
    grid._toggle_selection("USB_3")
    grid._open_btn.invoke()
    assert opened[-1] == ["USB_3"]


def test_mousewheel_bindings_only_on_preview_widgets(tk_root):
    existing = ttk.Entry(tk_root)
    existing.bind_all("<MouseWheel>", lambda _event: None)
    previous = existing.bind_all("<MouseWheel>")

    grid = PreviewGrid(tk_root, open_devices=lambda _serials: None)
    grid.set_devices([make_device()])
    card = grid._cards["USB_DEV_1"]
    assert grid._canvas.bind("<MouseWheel>")
    assert card._preview_label.bind("<MouseWheel>")
    assert existing.bind_all("<MouseWheel>") == previous

    grid.destroy()
    assert existing.bind_all("<MouseWheel>") == previous


def test_listbox_click_outside_items_ignored(tk_root, monkeypatch):
    """Клик ниже элементов списка в пустой области не должен переключать выбор."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)
    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])
    monkeypatch.setattr(grid._listbox, "nearest", lambda _: 0)
    monkeypatch.setattr(grid._listbox, "bbox", lambda _: (0, 5, 100, 20))

    assert grid.selected_serials() == []

    class FakeClickEvent:
        def __init__(self, y: int):
            self.y = y

    # Клик в пустую область далеко ниже элемента списка
    grid._on_listbox_click(FakeClickEvent(y=450))
    assert grid.selected_serials() == []

    # Клик по элементу списка переключает выбор
    grid._on_listbox_click(FakeClickEvent(y=15))
    assert grid.selected_serials() == ["USB_1"]


def test_set_preview_subsample_error_handled(tk_root, monkeypatch):
    """Сбой при subsample обрабатывается безопасно и очищает превью."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)
    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])

    # Подменяем subsample так, чтобы он вызывал ошибку
    def mock_subsample(self, *args, **kwargs):
        raise tk.TclError("Simulated subsample failure")

    monkeypatch.setattr(tk.PhotoImage, "subsample", mock_subsample)

    huge_png = make_png(300, 600)
    grid.set_preview("USB_1", huge_png)

    assert grid._previews.get("USB_1") is None
    assert grid._cards["USB_1"]._photo_ref is None


# ============================================================================
# Тесты для панели инструментов, поиска, фильтрации и согласованности
# ============================================================================


def test_toolbar_structure_and_widgets(tk_root):
    """Панель инструментов содержит поиск, фильтр, кнопки выбора и счетчик."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    assert hasattr(grid, "_toolbar")
    assert isinstance(grid._search_entry, tk.Entry)
    assert isinstance(grid._filter_combo, ttk.Combobox)
    assert grid._select_visible_btn.cget("text") == "Выбрать видимые"
    assert grid._deselect_btn.cget("text") == "Снять выбор"
    assert "0" in grid._count_label.cget("text")


def test_search_by_model_and_serial(tk_root):
    """Поиск по модели и serial (регистронезависимо) фильтрует устройства и обновляет счетчик."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_AAA", model="Pixel 7")
    dev2 = make_device("USB_BBB", model="Galaxy S23")
    dev3 = make_device("USB_CCC", model="Pixel 8")
    grid.set_devices([dev1, dev2, dev3])

    assert grid._count_label.cget("text") == "Все · 3"
    assert len(grid.visible_devices) == 3

    # Поиск по подстроке модели
    grid.set_search("pixel")
    assert [d.serial for d in grid.visible_devices] == ["USB_AAA", "USB_CCC"]
    assert len(grid.visible_devices) == 2
    assert grid._count_label.cget("text") == "Все · 3"

    # Поиск по серийному номеру
    grid.set_search("bbb")
    assert [d.serial for d in grid.visible_devices] == ["USB_BBB"]
    assert len(grid.visible_devices) == 1
    assert grid._count_label.cget("text") == "Все · 3"

    # Сброс поиска
    grid.set_search("")
    assert len(grid.visible_devices) == 3
    assert grid._count_label.cget("text") == "Все · 3"


def test_filter_by_readiness(tk_root):
    """Фильтрация: Все / Готовы / Не готовы."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev_ready1 = make_device("USB_R1", is_ready=True, state="device")
    dev_ready2 = make_device("USB_R2", is_ready=True, state="device")
    dev_unready = make_device("USB_U1", is_ready=False, state="unauthorized")
    grid.set_devices([dev_ready1, dev_ready2, dev_unready])

    # Фильтр только готовых
    grid.set_filter("ready")
    assert [d.serial for d in grid.visible_devices] == ["USB_R1", "USB_R2"]
    assert len(grid.visible_devices) == 2
    assert grid._count_label.cget("text") == "Все · 3"

    # Фильтр неготовых
    grid.set_filter("not_ready")
    assert [d.serial for d in grid.visible_devices] == ["USB_U1"]
    assert len(grid.visible_devices) == 1
    assert grid._count_label.cget("text") == "Все · 3"

    # Возврат ко всем
    grid.set_filter("all")
    assert len(grid.visible_devices) == 3
    assert grid._count_label.cget("text") == "Все · 3"


def test_select_visible_only_ready_and_preserves_hidden(tk_root):
    """«Выбрать видимые» выбирает только видимые готовые телефоны и сохраняет скрытый выбор."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_R1", is_ready=True, model="Pixel 7")
    dev2 = make_device("USB_U1", is_ready=False, model="Pixel 8")
    dev3 = make_device("USB_R2", is_ready=True, model="Galaxy S23")
    grid.set_devices([dev1, dev2, dev3])

    # Предварительно выбираем скрываемый телефон
    grid._toggle_selection("USB_R2")
    assert grid.selected_serials() == ["USB_R2"]

    # Фильтруем по "Pixel" (видны только USB_R1 и USB_U1, USB_R2 скрыт)
    grid.set_search("Pixel")
    assert [d.serial for d in grid.visible_devices] == ["USB_R1", "USB_U1"]

    # Нажимаем «Выбрать видимые»
    grid._select_visible_btn.invoke()

    # USB_R1 (видимый и готовый) выбран
    # USB_U1 (видимый, но НЕ готовый) НЕ выбран
    # USB_R2 (скрытый готовый) сохранил выбор
    assert grid.selected_serials() == ["USB_R1", "USB_R2"]
    assert grid._cards["USB_R1"].is_selected is True
    assert grid._cards["USB_U1"].is_selected is False
    assert grid._cards["USB_R2"].is_selected is True


def test_open_selected_launches_only_visible_ready_selected(tk_root):
    """Групповое «Открыть выбранные» запускает ТОЛЬКО видимые готовые выбранные телефоны."""
    opened = []
    reports = []
    grid = PreviewGrid(
        tk_root,
        open_devices=opened.append,
        on_open_selection=lambda serials, feedback: reports.append((serials, feedback)),
    )

    dev_r1 = make_device("USB_R1", is_ready=True, model="Pixel 8")
    dev_r2 = make_device("USB_R2", is_ready=True, model="Galaxy S23")
    dev_u1 = make_device("USB_U1", is_ready=False, model="Pixel 7")
    grid.set_devices([dev_r1, dev_r2, dev_u1])

    # Выбираем все 3 устройства
    grid._toggle_selection("USB_R1")
    grid._toggle_selection("USB_R2")
    grid._toggle_selection("USB_U1")
    assert grid.selected_serials() == ["USB_R1", "USB_R2", "USB_U1"]

    # Отфильтровываем по "Pixel" -> USB_R2 скрывается
    grid.set_search("Pixel")
    assert [d.serial for d in grid.visible_devices] == ["USB_R1", "USB_U1"]

    # Запуск «Открыть выбранные»:
    # USB_R1: видимый, готовый, выбран -> запускается
    # USB_R2: скрытый (отфильтрован) -> НЕ должен быть запущен!
    # USB_U1: видимый, но не готовый -> НЕ должен быть запущен!
    grid._open_btn.invoke()
    assert opened == []
    assert reports == [
        (["USB_R1"], "Пропущено 2: Pixel 7 (USB не готов), Galaxy S23 (скрыт фильтром)"),
    ]

    grid._toggle_selection("USB_R1")
    grid._open_btn.invoke()
    assert reports[-1][0] == []
    assert "Galaxy S23 (скрыт фильтром)" in reports[-1][1]


def test_saved_group_selects_only_visible_ready_devices_without_opening(tk_root):
    opened = MagicMock()
    grid = PreviewGrid(tk_root, open_devices=opened)
    grid.set_devices([
        make_device("group-visible", model="Pixel 8"),
        make_device("group-hidden", model="Galaxy S23"),
        make_device("group-unauthorized", is_ready=False, model="Pixel 7"),
        make_device("previous", model="Galaxy A12"),
    ])
    grid._toggle_selection("previous")
    grid.set_search("Pixel")

    grid.select_group(["group-hidden", "group-unauthorized", "group-visible", "disconnected"])

    assert grid.selected_serials() == ["group-visible"]
    assert grid.visible_ready_selection() == ["group-visible"]
    opened.assert_not_called()
    grid._open_btn.invoke()
    opened.assert_called_once_with(["group-visible"])


def test_deselect_button_clears_selection(tk_root):
    """Кнопка «Снять выбор» сбрасывает все выбранные устройства."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1")
    dev2 = make_device("USB_2")
    grid.set_devices([dev1, dev2])

    grid._toggle_selection("USB_1")
    grid._toggle_selection("USB_2")
    assert grid.selected_serials() == ["USB_1", "USB_2"]

    grid._deselect_btn.invoke()
    assert grid.selected_serials() == []
    assert grid._cards["USB_1"].is_selected is False
    assert grid._cards["USB_2"].is_selected is False


def test_selection_preserved_across_filter_toggles(tk_root):
    """Выбор сохраняется при переключении фильтров."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    dev2 = make_device("USB_2", is_ready=False)
    grid.set_devices([dev1, dev2])

    grid._toggle_selection("USB_1")
    assert grid.selected_serials() == ["USB_1"]

    # Переключаем фильтр на неготовые (USB_1 скрыт)
    grid.set_filter("not_ready")
    assert [d.serial for d in grid.visible_devices] == ["USB_2"]
    assert grid.selected_serials() == ["USB_1"]

    # Возвращаем фильтр на все устройства
    grid.set_filter("all")
    assert [d.serial for d in grid.visible_devices] == ["USB_1", "USB_2"]
    assert grid.selected_serials() == ["USB_1"]
    assert grid._cards["USB_1"].is_selected is True


def test_hidden_card_preview_preserved_and_reused(tk_root):
    """Живой кадр предпросмотра сохраняется и обновляется для скрытой карточки без перерисовки сетки."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    dev2 = make_device("USB_2", is_ready=True)
    grid.set_devices([dev1, dev2])

    png1 = make_png(100, 200, 0, 255, 0)
    grid.set_preview("USB_1", png1)
    assert grid._cards["USB_1"]._photo_ref is not None

    # Скрываем карточку USB_1 через поиск
    grid.set_search("USB_2")
    assert [d.serial for d in grid.visible_devices] == ["USB_2"]

    # Обновляем превью для скрытой карточки
    png2 = make_png(100, 200, 255, 0, 0)
    grid.set_preview("USB_1", png2)
    assert grid._previews.get("USB_1") is not None
    assert grid._cards["USB_1"]._photo_ref is not None

    # Показываем обратно карточку USB_1
    grid.set_search("")
    assert [d.serial for d in grid.visible_devices] == ["USB_1", "USB_2"]
    assert grid._cards["USB_1"]._photo_ref is not None


def test_aligned_projection_listbox_and_cards(tk_root):
    """Список слева и сетка карточек имеют единую проекцию при навигации и кликах."""
    opened = []
    grid = PreviewGrid(tk_root, open_devices=lambda s: opened.append(s))

    dev1 = make_device("USB_1", is_ready=True, model="A1")
    dev2 = make_device("USB_2", is_ready=True, model="B2")
    dev3 = make_device("USB_3", is_ready=True, model="A3")
    grid.set_devices([dev1, dev2, dev3])

    # Фильтруем по "A" (остаются USB_1 и USB_3)
    grid.set_search("A")
    assert len(grid.visible_devices) == 2
    assert grid._listbox.size() == 2

    # Клавиша Space на втором элементе видимой проекции (индекс 1 -> USB_3)
    grid._listbox.selection_set(1)
    grid._listbox.activate(1)
    grid._on_listbox_space()

    assert grid.selected_serials() == ["USB_3"]
    assert grid._cards["USB_3"].is_selected is True

    # Клавиша Return на втором элементе видимой проекции открывает USB_3
    grid._on_listbox_return()
    assert opened == [["USB_3"]]


def test_empty_state_when_filter_matches_no_devices(tk_root):
    """При отсутствии подходящих устройств отображается корректный статус."""
    grid = PreviewGrid(tk_root, open_devices=lambda s: None)

    dev1 = make_device("USB_1", is_ready=True)
    grid.set_devices([dev1])

    grid.set_search("non_existent_model_xyz")
    assert len(grid.visible_devices) == 0
    assert grid._empty_label.cget("text") == "Нет устройств, соответствующих фильтру"
    assert len(grid.visible_devices) == 0
    assert grid._count_label.cget("text") == "Все · 1"


def test_close_selected_respects_the_filter_and_keeps_the_selection(tk_root):
    closed = []
    grid = PreviewGrid(tk_root, open_devices=lambda _: None, close_devices=closed.append)
    grid.set_devices([
        make_device("USB_A", model="Pixel"),
        make_device("USB_B", model="Galaxy"),
        make_device("USB_C", model="Pixel"),
    ])
    grid.select_visible()
    grid.set_preview("USB_A", make_png())
    photo = grid._previews["USB_A"]
    assert grid._close_btn.instate(["disabled"])

    grid.set_closeable_serials({"USB_A", "USB_B"})
    grid.set_search("Pixel")
    assert grid._close_btn.instate(["!disabled"])
    grid._close_btn.invoke()
    assert closed == [["USB_A"]]
    assert grid.selected_serials() == ["USB_A", "USB_B", "USB_C"]
    assert grid._previews["USB_A"] is photo

    grid.set_search("")
    grid._close_btn.invoke()
    assert closed == [["USB_A"], ["USB_A", "USB_B"]]


def test_hidden_or_unselected_windows_cannot_enable_close(tk_root):
    closed = []
    grid = PreviewGrid(tk_root, open_devices=lambda _: None, close_devices=closed.append)
    grid.set_devices([make_device("USB_A"), make_device("USB_B")])
    active = {"USB_A"}
    grid.set_closeable_serials(active)
    active.clear()
    assert grid._close_btn.instate(["disabled"])

    grid.select_visible()
    assert grid._close_btn.instate(["!disabled"])
    grid.set_search("USB_B")
    assert grid._close_btn.instate(["disabled"])
    assert grid._on_close_return(None) == "break"
    assert closed == []


def test_proxy_receives_only_selected_visible_physical_usb_devices(tk_root):
    calls = []
    grid = PreviewGrid(tk_root, open_devices=lambda _: None, configure_proxy=calls.append)
    pixel = make_device("USB_A", model="Pixel")
    pixel.usb_info = "1-1"
    galaxy = make_device("USB_B", model="Galaxy")
    galaxy.usb_info = "1-2"
    unknown = make_device("USB_C", model="Pixel")
    grid.set_devices([pixel, galaxy, unknown])
    assert grid._proxy_btn.instate(["disabled"])

    grid.select_visible()
    grid.set_search("Pixel")
    grid._proxy_btn.invoke()
    assert calls == [[pixel]]

    grid.set_search("USB_C")
    assert grid._proxy_btn.instate(["disabled"])
    grid._proxy_btn.invoke()
    assert calls == [[pixel]]


def test_set_device_names_search_list_and_cards(tk_root, monkeypatch):
    """Мини-карточка показывает имя и заряд, модель остаётся доступной для поиска."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    dev1 = make_device("USB_1", model="Pixel 8a")
    dev2 = make_device("USB_2", model="Galaxy S23")
    grid.set_devices([dev1, dev2])

    card1 = grid._cards["USB_1"]
    card2 = grid._cards["USB_2"]

    # До установки пользовательских имен — стандартный вид
    assert card1._name_label.cget("text") == "Pixel 8a"
    assert "Pixel 8a" in grid._listbox.get(0)

    # Устанавливаем серверные имена
    grid.set_device_names({"USB_1": "Рабочий Тест 1"})
    assert card1._name_label.cget("text") == "Рабочий Тест 1"
    assert card1.custom_name == "Рабочий Тест 1"
    card1.set_battery(78)
    assert card1._battery_label.cget("text") == "78%"
    assert list(card1._title_row.winfo_children()) == [card1._name_label, card1._battery_label]

    # card2 без серверного имени сохраняет обычный вид
    assert card2._name_label.cget("text") == "Galaxy S23"

    # В списке отображается пользовательское имя
    assert grid._listbox.get(0).strip(" □✓") == "Рабочий Тест 1"

    # Поиск по серверному имени
    grid.set_search("Рабочий")
    assert [d.serial for d in grid.visible_devices] == ["USB_1"]

    # Поиск по исходной модели по-прежнему работает
    grid.set_search("Pixel")
    assert [d.serial for d in grid.visible_devices] == ["USB_1"]

    with monkeypatch.context() as patch:
        patch.setattr(card1._name_label, "winfo_width", lambda: 60)
        card1._update_title()
        assert card1._name_label.cget("text").endswith("…")
        assert card1._name_font.measure(card1._name_label.cget("text")) <= 56
        assert card1._battery_label.cget("text") == "78%"

    # Сброс имен возвращает исходный вид
    grid.set_device_names({})
    assert card1._name_label.cget("text") == "Pixel 8a"


def test_set_preview_source_labels_and_active_data(tk_root):
    """Заголовок показывает источник кадра и сохраняет состояние USB-устройства."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    dev = make_device("USB_1", is_ready=True)
    grid.set_devices([dev])
    card = grid._cards["USB_1"]

    # Источник 'video' без полученных активных данных отображается как 'Ожидание'
    grid.set_preview_source("USB_1", "video")
    assert card.source_text == "Ожидание"
    assert card.preview_source == "video"
    assert card._header.status_label.cget("text") == "● Ожидание"
    assert card.status == "Готов · USB"

    # Получение активного кадра переключает метку в 'Видео'
    grid.set_preview("USB_1", make_png())
    assert card.source_text == "Видео"
    assert card.has_frame is True

    # Переключение на 'snapshot' с имеющимся кадром отображает 'Снимок'
    grid.set_preview_source("USB_1", "snapshot")
    assert card.source_text == "Снимок"

    # Переключение на 'pending'
    grid.set_preview_source("USB_1", "pending")
    assert card.source_text == "Ожидание"

    # Переключение на None при сохраненном кадре помечает как 'Пауза' и сохраняет миниатюру
    grid.set_preview_source("USB_1", None)
    assert card.source_text == "Пауза"
    assert card.has_frame is True
    assert card._photo_ref is not None


def test_cached_frame_paused_and_reconnect_discard(tk_root):
    """Кэшированный кадр сохраняется как пауза при untargeted, но сбрасывается при reconnect/исчезновении."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    dev = make_device("USB_1", is_ready=True)
    dev.transport_id = "1"
    grid.set_devices([dev])

    # Устанавливаем кадр
    grid.set_preview("USB_1", make_png())
    card = grid._cards["USB_1"]
    assert card.has_frame is True

    # Помечаем untargeted (source=None): пауза с сохранением кадра
    grid.set_preview_source("USB_1", None)
    assert card.source_text == "Пауза"
    assert card.has_frame is True
    assert grid._previews.get("USB_1") is not None

    # Переподключение (новый transport_id) сбрасывает устаревший кадр
    dev_reconnected = make_device("USB_1", is_ready=True)
    dev_reconnected.transport_id = "2"
    grid.set_devices([dev_reconnected])
    assert card.has_frame is False
    assert grid._previews.get("USB_1") is None
    assert card.source_text == ""

    # Потеря готовности сбрасывает кадр и метку источника
    grid.set_preview("USB_1", make_png())
    assert card.has_frame is True
    dev_offline = make_device("USB_1", is_ready=False, state="offline")
    dev_offline.transport_id = "2"
    grid.set_devices([dev_offline])
    assert card.has_frame is False
    assert grid._previews.get("USB_1") is None

    # Исчезновение устройства удаляет карточку
    grid.set_devices([])
    assert "USB_1" not in grid._cards


def test_unauthorized_instruction_text(tk_root):
    """Неавторизованное устройство отображает компактный статус в заголовке и инструкцию в центре."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    dev = make_device("USB_UNAUTH", is_ready=False, state="unauthorized")
    grid.set_devices([dev])

    card = grid._cards["USB_UNAUTH"]
    state_text = card._header.status_label.cget("text")
    assert "Нет допуска" in state_text
    middle_text = card._preview_label.cget("text").lower()
    assert "разблокируйте" in middle_text
    assert "отладку" in middle_text or "usb" in middle_text
    assert "разблокируйте" in card.unauthorized_text.lower()
    assert card._preview_label.cget("wraplength") > 0


def test_preview_targets_viewport_bounds_and_enumeration_index(tk_root):
    """preview_targets вычисляет границы один раз и сохраняет выбор и геометрию карточек."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    grid.pack(fill=tk.BOTH, expand=True)

    devs = [make_device(f"DEV_{i:02d}", is_ready=True) for i in range(10)]
    grid.set_devices(devs)

    # bounds вычисляются корректно
    bounds = grid._viewport_bounds()
    assert len(bounds) == 3
    v_top, v_bottom, cols = bounds
    assert v_bottom > v_top
    assert cols >= 1

    # Прямой вызов _card_intersects_viewport с явными параметрами и без них возвращает одинаковый результат
    assert grid._card_intersects_viewport("DEV_00") == grid._card_intersects_viewport("DEV_00", index=0, bounds=bounds)

    # Выбор приоритезирует выбранные устройства
    grid._toggle_selection("DEV_05")
    targets = grid.preview_targets()
    assert targets[0].serial == "DEV_05"


def test_preview_targets_ready_and_filter_priority(tk_root):
    """preview_targets возвращает только готовые телефоны из фильтра с приоритетом выбора."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    ready1 = make_device("READY_1", is_ready=True)
    ready2 = make_device("READY_2", is_ready=True)
    unready = make_device("UNREADY", is_ready=False, state="unauthorized")
    grid.set_devices([ready1, ready2, unready])

    # Никто не выбран — оба готовых входят
    targets = grid.preview_targets()
    assert [d.serial for d in targets] == ["READY_1", "READY_2"]

    # Выбираем READY_2 — он идет первым
    grid._toggle_selection("READY_2")
    targets = grid.preview_targets()
    assert [d.serial for d in targets] == ["READY_2", "READY_1"]

    # Фильтруем по READY_1 — READY_2 скрыт фильтром и не попадает в targets
    grid.set_search("READY_1")
    targets = grid.preview_targets()
    assert [d.serial for d in targets] == ["READY_1"]

    # Групповые действия сохраняют видимый выбор независимо от canvas
    grid.set_search("")
    grid.select_visible()
    assert set(grid.selected_serials()) == {"READY_1", "READY_2"}


def test_preview_targets_scrolling_and_21_plus_devices(tk_root):
    """preview_targets поддерживает 21+ устройств через прокрутку и соблюдает лимит 20."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    grid.pack(fill=tk.BOTH, expand=True)

    # 25 готовых USB-устройств
    devs = [make_device(f"DEV_{i:02d}", is_ready=True) for i in range(25)]
    grid.set_devices(devs)

    # Детерминированная симуляция геометрии холста до компоновки (pre-layout)
    canvas_w = 1
    canvas_h = 1
    scroll_y = 0.0
    grid._canvas.winfo_width = lambda: canvas_w
    grid._canvas.winfo_height = lambda: canvas_h
    grid._canvas.canvasy = lambda y: float(y) + scroll_y
    for card in grid._cards.values():
        card.winfo_height = lambda: 1
        card.winfo_y = lambda: 0

    targets = grid.preview_targets()
    # Никогда не превышает 20
    assert len(targets) <= 20
    assert len(targets) > 0
    # Проверяем стабильный порядок
    serials = [d.serial for d in targets]
    assert serials == sorted(serials)

    # Устройство 24 вне начального viewport при высоте по умолчанию
    assert "DEV_24" not in serials

    # Фильтрация по "DEV_24" выводит его в targets
    grid.set_search("DEV_24")
    assert [d.serial for d in grid.preview_targets()] == ["DEV_24"]
    grid.set_search("")

    # Выбор DEV_24 делает его приоритетным независимо от положения прокрутки
    grid._toggle_selection("DEV_24")
    new_targets = grid.preview_targets()
    assert new_targets[0].serial == "DEV_24"
    assert len(new_targets) <= 20

    # Моделируем геометрию размещенного холста (окно 1100x650) и прокрутку
    cols = max(1, 800 // CARD_SLOT_WIDTH)
    grid._columns = cols
    canvas_w = 800
    canvas_h = 600
    card_h = 350
    total_h = 4 + (((len(devs) - 1) // cols) + 1) * 358

    def fake_yview_moveto(frac):
        nonlocal scroll_y
        max_scroll = max(0, total_h - canvas_h)
        scroll_y = float(frac) * max_scroll

    grid._canvas.yview_moveto = fake_yview_moveto

    for dev in devs:
        s = dev.serial
        card = grid._cards[s]
        card.winfo_height = lambda: card_h

        def make_y(serial):
            return lambda: 4 + (
                next((i for i, d in enumerate(grid._visible_devices) if d.serial == serial), 0) // cols
            ) * 358

        card.winfo_y = make_y(s)

    grid._canvas.yview_moveto(1.0)
    scrolled_targets = grid.preview_targets()
    assert len(scrolled_targets) <= 20
    # Выбранное устройство DEV_24 всегда первое
    assert scrolled_targets[0].serial == "DEV_24"
    # DEV_23 (в самом низу) тоже попадает в цели
    scrolled_serials = {d.serial for d in scrolled_targets}
    assert "DEV_23" in scrolled_serials


def test_macos_coalesced_pixel_scroll_and_destroy_cancels_timer(tk_root, monkeypatch):
    """На macOS мелкие события колеса объединяются в пиксельную прокрутку и отменяются при destroy."""
    monkeypatch.setattr("desktop.preview_grid.sys.platform", "darwin")
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    grid.set_devices([make_device(f"DEV_{i}") for i in range(6)])

    assert int(grid._canvas.cget("yscrollincrement")) == 1

    scroll_calls = []
    monkeypatch.setattr(grid._canvas, "yview_scroll", lambda amount, what: scroll_calls.append((amount, what)))

    class FakeWheelEvent:
        def __init__(self, delta: int, widget=None):
            self.delta = delta
            self.num = None
            self.widget = widget or grid._canvas

    # Несколько мелких trackpad-событий объединяются в один вызов yview_scroll
    grid._on_mousewheel(FakeWheelEvent(1))
    grid._on_mousewheel(FakeWheelEvent(4))
    grid._on_mousewheel(FakeWheelEvent(-1))
    assert scroll_calls == []
    assert grid._scroll_after_id is not None

    import _tkinter

    tk_root.tk.call("after", 20)
    tk_root.tk.dooneevent(_tkinter.TIMER_EVENTS | _tkinter.DONT_WAIT)
    assert scroll_calls == [(-8, "units")]
    assert grid._scroll_after_id is None

    # destroy отменяет отложенный таймер прокрутки
    scroll_calls.clear()
    grid._on_mousewheel(FakeWheelEvent(-3))
    pending = grid._scroll_after_id
    assert pending is not None
    grid.destroy()
    assert pending not in tk_root.tk.call("after", "info")
    assert scroll_calls == []


def test_windows_linux_scroll_preserved(tk_root, monkeypatch):
    """Колесо Windows/Linux по-прежнему прокручивает фиксированными шагами."""
    monkeypatch.setattr("desktop.preview_grid.sys.platform", "linux")
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    grid.set_devices([make_device("DEV_1")])

    scroll_calls = []
    monkeypatch.setattr(grid._canvas, "yview_scroll", lambda amount, what: scroll_calls.append((amount, what)))

    class FakeEvent:
        def __init__(self, *, num=None, delta=0, widget=None):
            self.num = num
            self.delta = delta
            self.widget = widget or grid._canvas

    grid._on_mousewheel(FakeEvent(num=4))
    grid._on_mousewheel(FakeEvent(num=5))
    grid._on_mousewheel(FakeEvent(delta=240))
    grid._on_mousewheel(FakeEvent(delta=-120))
    assert scroll_calls == [(-1, "units"), (1, "units"), (-2, "units"), (1, "units")]


def test_stable_layout_and_listbox_skip_redundant_rebuilds(tk_root, monkeypatch):
    """Повторный set_devices с тем же составом не перестраивает сетку карточек и список."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    devs = [make_device("DEV_1"), make_device("DEV_2")]
    grid.set_devices(devs)

    card_grid_calls = []
    listbox_delete_calls = []
    monkeypatch.setattr(grid._cards["DEV_1"], "grid", lambda **kw: card_grid_calls.append(kw))
    orig_delete = grid._listbox.delete
    monkeypatch.setattr(grid._listbox, "delete", lambda *a: (listbox_delete_calls.append(a), orig_delete(*a)))

    grid.set_devices(devs)
    assert card_grid_calls == []
    assert listbox_delete_calls == []


def test_row_and_card_colors_only_checked_accent_and_unavailable_muted(tk_root):
    """Акцент у отмеченных, нейтральный фокус списка, приглушённые подписи недоступных устройств."""
    grid = PreviewGrid(tk_root, open_devices=lambda _: None)
    ready = make_device("READY_1", is_ready=True, model="Pixel 8")
    unauth = make_device("UNAUTH_1", is_ready=False, state="unauthorized", model="Pixel 7")
    offline = make_device("OFF_1", is_ready=False, state="offline", model="Galaxy S23")
    grid.set_devices([ready, unauth, offline])

    # Фокус/текущая строка списка отличается от отметки устройства
    assert grid._listbox.cget("selectbackground") != theme.SELECTED
    assert grid._listbox.cget("selectforeground") != theme.ACCENT

    # Неотмеченный готовый элемент нейтральный
    assert grid._listbox.itemcget(0, "foreground") == theme.TEXT
    assert grid._listbox.itemcget(0, "background") == theme.RECESS

    # В строках недоступных устройств видны только имена.
    assert grid._listbox.itemcget(1, "foreground") == theme.MUTED
    assert grid._listbox.get(1).strip(" □✓") == "Pixel 7"
    assert grid._listbox.itemcget(2, "foreground") == theme.MUTED
    assert grid._listbox.get(2).strip(" □✓") == "Galaxy S23"

    # Мини-карточки: неотмеченная готовая нейтральна, недоступная приглушена
    ready_card = grid._cards["READY_1"]
    unauth_card = grid._cards["UNAUTH_1"]
    assert ready_card.cget("bg") == theme.SURFACE
    assert ready_card._header.status_label.cget("fg") == theme.SUCCESS
    assert unauth_card._header.status_label.cget("fg") == theme.WARNING
    assert unauth_card._name_label.cget("fg") == theme.MUTED

    # Hover по неотмеченной карточке не выделяет её как отмеченную
    ready_card._on_mouse_enter(None)
    assert ready_card.cget("bg") == theme.SURFACE
    assert ready_card.cget("highlightbackground") != theme.ACCENT

    # Отмечаем готовое устройство — акцент появляется только у него
    grid._toggle_selection("READY_1")
    assert grid._listbox.itemcget(0, "foreground") == theme.ACCENT
    assert grid._listbox.itemcget(0, "background") == theme.SELECTED
    assert grid._listbox.itemcget(0, "selectbackground") == theme.SELECTED
    assert ready_card.cget("bg") == theme.SELECTED
    assert ready_card.cget("highlightbackground") == theme.ACCENT
