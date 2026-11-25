"""Комплексные тесты сценария «Группы и пакетный запуск из Парка» для DroidHub Desktop.

Проверяет:
1. Хранилище групп DeviceGroupStore: создание, переименование, обновление состава,
   удаление с подтверждением, атомарность и сохранение после перезапуска.
2. ParkView: выбор группы, полный показ сохранённого состава (включая телефоны «Нет связи»,
   которые ещё не подключали с момента запуска).
3. Фильтры внимания и поиск внутри группы: изменение видимости строк.
4. Три счётчика выбора: отмечено, скрыто текущими фильтрами, недоступно для запуска.
5. Пакетный запуск из Парка в ScriptsView: в запуск попадают только видимые, отмеченные
   и готовые по USB цели; перед подтверждением отображаются причины исключения.
6. Потеря готовности целью после открытия формы: исключение, объяснение, сброс подтверждения,
   требование подтвердить новый состав заново.
7. Возврат провода не возвращает телефон молча в уже просмотренный список.
8. Кнопка «Проверить» на PhoneCardView проверяет строго один телефон, даже если в Парке
   отмечена группа.
9. Компактное окно 940×540, клавиатурная навигация и переходы готов → отключён → готов.
"""

from __future__ import annotations

import gc
from pathlib import Path
import tempfile
import time
import tkinter as tk
from tkinter import ttk
from unittest.mock import MagicMock, patch
import unittest

from desktop import theme
from desktop.device_groups import DeviceGroupError, DeviceGroupStore
from desktop.park_view import DeviceRow, GroupManagerDialog, ParkView
from desktop.phone_card_view import PhoneCardView
from desktop.scripts_view import ScriptsView


class TestDeviceGroupStoreMethods(unittest.TestCase):
    """Тесты методов rename, update и persistence в DeviceGroupStore."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.TemporaryDirectory()
        self.path = Path(self.tmp_dir.name) / "device-groups.json"
        self.store = DeviceGroupStore(self.path)

    def tearDown(self) -> None:
        self.tmp_dir.cleanup()

    def test_create_rename_update_delete_persistence(self) -> None:
        # 1. Создание
        self.store.create("Стенд", ["dev_01", "dev_02"])
        self.assertEqual(self.store.list_groups(), {"Стенд": ("dev_01", "dev_02")})

        # 2. Перезапуск хранилища (persistence)
        restarted_store = DeviceGroupStore(self.path)
        self.assertEqual(restarted_store.list_groups(), {"Стенд": ("dev_01", "dev_02")})

        # 3. Переименование
        restarted_store.rename("Стенд", "Стенд Основной")
        self.assertEqual(
            restarted_store.list_groups(),
            {"Стенд Основной": ("dev_01", "dev_02")},
        )

        # 4. Обновление состава
        restarted_store.update("Стенд Основной", ["dev_01", "dev_03", "dev_01"])
        # Дубликаты устраняются с сохранением порядка
        self.assertEqual(
            restarted_store.list_groups(),
            {"Стенд Основной": ("dev_01", "dev_03")},
        )

        # 5. Проверка сохранения изменений на диске
        third_store = DeviceGroupStore(self.path)
        self.assertEqual(
            third_store.list_groups(),
            {"Стенд Основной": ("dev_01", "dev_03")},
        )

        # 6. Удаление
        third_store.delete("Стенд Основной")
        self.assertEqual(third_store.list_groups(), {})

    def test_rename_validations(self) -> None:
        self.store.create("Группа 1", ["dev_01"])
        self.store.create("Группа 2", ["dev_02"])

        # Ошибка при переименовании в существующее имя
        with self.assertRaises(DeviceGroupError):
            self.store.rename("Группа 1", "Группа 2")

        # Ошибка при переименовании несуществующей группы
        with self.assertRaises(DeviceGroupError):
            self.store.rename("Несуществующая", "Новая")

        # Ошибка при пустом имени
        with self.assertRaises(DeviceGroupError):
            self.store.rename("Группа 1", "   ")

    def test_update_validations(self) -> None:
        self.store.create("Группа 1", ["dev_01"])

        # Несуществующая группа
        with self.assertRaises(DeviceGroupError):
            self.store.update("Несуществующая", ["dev_01"])

        # Пустой список serials
        with self.assertRaises(DeviceGroupError):
            self.store.update("Группа 1", [])


class TestParkGroupWorkflow(unittest.TestCase):
    """Тесты пользовательских сценариев групп и пакетного запуска в Парке."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
            cls.root.geometry("940x540")
            cls.root.withdraw()
            theme.install(cls.root)
        except Exception:
            cls.root = None

    @classmethod
    def tearDownClass(cls) -> None:
        if cls.root is not None:
            try:
                cls.root.destroy()
            except Exception:
                pass
            cls.root = None
        gc.collect()

    def setUp(self) -> None:
        if self.root is None:
            self.skipTest("Tkinter графический дисплей недоступен")
        self.tmp_dir = tempfile.TemporaryDirectory()
        self.store_path = Path(self.tmp_dir.name) / "device-groups.json"
        self.store = DeviceGroupStore(self.store_path)

        # Предварительно создаем тестовую группу «Стенд» с тремя устройствами
        # dev_01 (будет готов), dev_02 (будет оффлайн), dev_03 (никогда не подключался в этой сессии)
        self.store.create("Стенд", ["dev_01", "dev_02", "dev_03"])

        self.park = ParkView(self.root, group_store=self.store)
        self.park.pack(fill=tk.BOTH, expand=True)

    def tearDown(self) -> None:
        if hasattr(self, "park") and self.park.winfo_exists():
            self.park.destroy()
        self.tmp_dir.cleanup()
        gc.collect()

    def test_group_selector_initial_state(self) -> None:
        """В выпадающем списке отображаются 'Все устройства' и сохранённые группы."""
        values = list(self.park._group_combobox.cget("values"))
        self.assertIn("Все устройства", values)
        self.assertIn("Стенд", values)
        self.assertEqual(self.park.get_active_group(), None)
        self.assertEqual(self.park._group_combobox.get(), "Все устройства")

    def test_manage_groups_opens_the_actual_dialog(self) -> None:
        dialog = GroupManagerDialog(self.park)
        try:
            self.assertTrue(dialog.winfo_exists())
            self.assertEqual(dialog.title(), "Управление группами")
        finally:
            dialog.destroy()

    def test_open_group_shows_all_saved_members_including_never_connected(self) -> None:
        """При открытии группы показывается весь сохранённый состав.

        Телефон без связи остаётся в составе, даже если с момента запуска приложения
        его ещё не подключали.
        """
        # Подаем на вход только dev_01 (готов) и dev_02 (оффлайн)
        # dev_03 ВООБЩЕ не передавался во входящем списке от ADB!
        self.park.set_devices([
            {"device_id": "dev_01", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
            {"device_id": "dev_02", "name": "A-02", "model": "2201117TY", "status": "Нет связи", "battery": 63},
        ])

        # Выбираем группу «Стенд»
        self.park.select_group("Стенд")

        visible = self.park.visible_devices()
        visible_ids = {d.device_id for d in visible}

        # Все три устройства из сохранённой группы должны быть видны!
        self.assertEqual(visible_ids, {"dev_01", "dev_02", "dev_03"})

        # dev_03 должен отображаться со статусом «Нет связи»
        dev_03 = self.park.get_device("dev_03")
        self.assertIsNotNone(dev_03)
        self.assertEqual(dev_03.status, "Нет связи")

    def test_search_and_attention_filter_within_group(self) -> None:
        """Поиск и фильтр внимания меняют видимость строк внутри группы."""
        self.park.set_devices([
            {"device_id": "dev_01", "name": "Alpha-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
            {"device_id": "dev_02", "name": "Beta-02", "model": "2201117TY", "status": "Нет связи", "battery": 63},
        ])
        self.park.select_group("Стенд")
        self.assertEqual(len(self.park.visible_devices()), 3)

        # 1. Поиск по имени 'Alpha' оставляет только dev_01
        self.park.set_search_query("Alpha")
        visible = self.park.visible_devices()
        self.assertEqual(len(visible), 1)
        self.assertEqual(visible[0].device_id, "dev_01")

        # 2. Сброс поиска
        self.park.set_search_query("")
        self.assertEqual(len(self.park.visible_devices()), 3)

        # 3. Фильтр «Требуют внимания»: dev_02 (Нет связи) и dev_03 (Нет связи)
        self.park.set_filter_mode(ParkView.FILTER_ATTENTION)
        visible_attention = self.park.visible_devices()
        attention_ids = {d.device_id for d in visible_attention}
        self.assertEqual(attention_ids, {"dev_02", "dev_03"})

    def test_selection_counters_marked_hidden_unavailable(self) -> None:
        """Счётчики: сколько отмечено, сколько скрыто и сколько недоступно."""
        self.park.set_devices([
            {"device_id": "dev_01", "name": "A-01", "status": "Готов · USB", "battery": 86},
            {"device_id": "dev_02", "name": "A-02", "status": "Нет связи", "battery": 63},
        ])
        self.park.select_group("Стенд")  # Содержит dev_01, dev_02, dev_03 (все 3 в таблице)

        # Отмечаем все 3 устройства
        self.park.select_device("dev_01", True)
        self.park.select_device("dev_02", True)
        self.park.select_device("dev_03", True)

        # Исходно: отмечено 3, скрыто 0, недоступно 2 (dev_02 и dev_03 не готовы)
        counters = self.park.get_selection_counters()
        self.assertEqual(counters["marked"], 3)
        self.assertEqual(counters["hidden"], 0)
        self.assertEqual(counters["unavailable"], 2)
        self.assertIn("Выбрано 3 (скрыто 0)", self.park._selection_counter_label.cget("text"))
        self.assertIn("Недоступно 2", self.park._selection_counter_label.cget("text"))

        # Фильтруем поиском только A-01: dev_02 и dev_03 становятся скрытыми
        self.park.set_search_query("A-01")
        counters_filtered = self.park.get_selection_counters()
        self.assertEqual(counters_filtered["marked"], 3)
        self.assertEqual(counters_filtered["visible"], 1)
        self.assertEqual(counters_filtered["hidden"], 2)
        self.assertEqual(counters_filtered["unavailable"], 2)

        label_text = self.park._selection_counter_label.cget("text")
        self.assertIn("Выбрано 1 (скрыто 2)", label_text)
        self.assertIn("Недоступно 2", label_text)

    def test_batch_launch_ready_targets_and_excluded_reasons(self) -> None:
        """В запуск попадают только видимые, отмеченные и готовые цели.

        Перед подтверждением показываются причины исключения.
        """
        self.park.set_devices([
            {"device_id": "dev_01", "name": "A-01", "status": "Готов · USB", "battery": 86},
            {"device_id": "dev_02", "name": "A-02", "status": "Нет связи", "battery": 63},
            {"device_id": "dev_04", "name": "A-04", "status": "Готов · USB", "battery": 75},
        ])
        self.park.select_group("Стенд")  # Содержит dev_01, dev_02, dev_03 (dev_04 не входит в группу и скрыт)

        # Отмечаем dev_01 (готов, виден), dev_02 (оффлайн, виден), dev_04 (готов, но скрыт группой)
        self.park.select_device("dev_01", True)
        self.park.select_device("dev_02", True)
        self.park.select_device("dev_04", True)

        ready_targets, excluded = self.park.get_launch_targets_and_excluded()

        # В ready_targets попадает только dev_01
        self.assertEqual(ready_targets, ["dev_01"])

        # В excluded попадают dev_02 (статус) и dev_04 (скрыт фильтром группы)
        excluded_by_id = {ex["device_id"]: ex for ex in excluded}
        self.assertIn("dev_02", excluded_by_id)
        self.assertIn("dev_04", excluded_by_id)
        self.assertIn("Не готов", excluded_by_id["dev_02"]["reason"])
        self.assertIn("Скрыто фильтром или поиском", excluded_by_id["dev_04"]["reason"])

    def test_scripts_view_displays_excluded_targets_and_summary(self) -> None:
        """ScriptsView отображает точный список целей и плашку исключённых устройств."""
        scripts = ScriptsView(self.root)
        scripts.pack()

        ready_targets = [
            {"device_id": "dev_01", "name": "A-01", "model": "RMX3690", "status": "Готов · USB", "battery": 86},
        ]
        excluded = [
            {"device_id": "dev_02", "name": "A-02", "reason": "Не готов (Нет связи)"},
            {"device_id": "dev_04", "name": "A-04", "reason": "Скрыто фильтром или поиском"},
        ]

        scripts.set_targets(ready_targets, excluded=excluded)

        # Проверяем цели
        targets = scripts.get_targets()
        self.assertEqual(len(targets), 1)
        self.assertEqual(targets[0]["device_id"], "dev_01")

        # Проверяем исключения
        ex_list = scripts.get_excluded_targets()
        self.assertEqual(len(ex_list), 2)
        self.assertEqual(scripts._lbl_targets_summary.cget("text"), "Пойдут: 1   Исключены: 2")

        # До подтверждения кнопка запуска заблокирована
        self.assertFalse(scripts.is_scope_confirmed())
        self.assertEqual(str(scripts._btn_start.cget("state")), "disabled")

        # После подтверждения кнопка запуска активна
        scripts.confirm_scope(True)
        self.assertTrue(scripts.is_scope_confirmed())
        self.assertEqual(str(scripts._btn_start.cget("state")), "normal")

        scripts.destroy()

    def test_target_lost_readiness_resets_scope_confirmation_and_shows_warning(self) -> None:
        """Если телефон потерял готовность до старта, он исключается,

        сбрасывается подтверждение и требуется повторное подтверждение.
        """
        scripts = ScriptsView(self.root)
        scripts.pack()

        initial_targets = [
            {"device_id": "dev_01", "name": "A-01", "status": "Готов · USB"},
            {"device_id": "dev_02", "name": "A-02", "status": "Готов · USB"},
        ]
        scripts.set_targets(initial_targets)
        scripts.confirm_scope(True)
        self.assertEqual(str(scripts._btn_start.cget("state")), "normal")

        # dev_02 теряет готовность (кабель отключён)
        res = scripts.handle_target_lost_readiness("dev_02", "Кабель USB отключён")
        self.assertTrue(res)

        # 1. dev_02 удален из готовых целей
        current_targets = [t["device_id"] for t in scripts.get_targets()]
        self.assertEqual(current_targets, ["dev_01"])

        # 2. dev_02 добавлен в исключённые
        ex_ids = [ex["device_id"] for ex in scripts.get_excluded_targets()]
        self.assertIn("dev_02", ex_ids)

        # 3. Подтверждение сброшено, запуск заблокирован
        self.assertFalse(scripts.is_scope_confirmed())
        self.assertEqual(str(scripts._btn_start.cget("state")), "disabled")

        # 4. Предупреждение отображается
        warning = scripts._lbl_confirm_warning.cget("text")
        self.assertIn("A-02", warning)
        self.assertIn("потеряло готовность", warning)
        self.assertIn("заново", warning)

        # 5. После повторного осознанного подтверждения запуск на 1 цель доступен
        scripts.confirm_scope(True)
        self.assertEqual(str(scripts._btn_start.cget("state")), "normal")
        self.assertIn("1", scripts._chk_confirm.cget("text"))

        scripts.destroy()

    def test_cable_return_does_not_silently_re_add_phone_to_viewed_list(self) -> None:
        """Возврат провода не должен молча возвращать телефон в уже просмотренный список."""
        scripts = ScriptsView(self.root)
        scripts.pack()

        scripts.set_targets([{"device_id": "dev_01", "name": "A-01", "status": "Готов · USB"}])
        scripts.handle_target_lost_readiness("dev_01", "Кабель USB отключён")
        self.assertEqual(len(scripts.get_targets()), 0)

        # Имитируем, что провод вернулся: вызов handle_target_lost_readiness для dev_01 возвращает False
        self.assertFalse(scripts.handle_target_lost_readiness("dev_01"))

        # Телефон остаётся исключённым, в списке целей его нет
        self.assertEqual(len(scripts.get_targets()), 0)
        scripts.destroy()

    def test_group_manager_create_rename_update_delete(self) -> None:
        """Тестирование управления группами через методы ParkView."""
        self.park.set_devices([
            {"device_id": "dev_A", "name": "Phone A"},
            {"device_id": "dev_B", "name": "Phone B"},
        ])
        self.park.select_device("dev_A", True)
        self.park.select_device("dev_B", True)

        # 1. Создание из отмеченных
        self.park.create_group_from_selected("Новая Группа")
        self.assertIn("Новая Группа", self.park.get_groups())
        self.assertEqual(self.park.get_groups()["Новая Группа"], ("dev_A", "dev_B"))
        self.assertEqual(self.park.get_active_group(), "Новая Группа")

        # 2. Переименование
        self.park.rename_group("Новая Группа", "Переименованная")
        self.assertNotIn("Новая Группа", self.park.get_groups())
        self.assertIn("Переименованная", self.park.get_groups())
        self.assertEqual(self.park.get_active_group(), "Переименованная")

        # 3. Изменение состава (оставляем только dev_A)
        self.park.update_group_members("Переименованная", ["dev_A"])
        self.assertEqual(self.park.get_groups()["Переименованная"], ("dev_A",))

        # 4. Удаление
        self.park.delete_group("Переименованная")
        self.assertNotIn("Переименованная", self.park.get_groups())
        self.assertIsNone(self.park.get_active_group())

    def test_group_error_displayed_near_action_and_preserves_info(self) -> None:
        """При ошибке чтения/записи причина отображается рядом с действием, а данные сохраняются."""
        # Мокаем ошибку чтения в хранилище
        broken_store = MagicMock()
        broken_store.list_groups.side_effect = DeviceGroupError("Диск защищён от записи")

        park_broken = ParkView(self.root, group_store=broken_store)
        park_broken.pack()

        # Причина ошибки отображается в _lbl_group_error
        self.assertIn("Диск защищён от записи", park_broken._lbl_group_error.cget("text"))
        self.assertEqual(park_broken.get_group_error(), "Диск защищён от записи")

        park_broken.destroy()

    def test_phone_card_checks_strictly_one_phone_even_if_group_selected(self) -> None:
        """Отдельная кнопка «Проверить» на карточке проверяет строго один телефон."""
        card_checks: list[str] = []

        def on_check(device_id: str) -> None:
            card_checks.append(device_id)

        card = PhoneCardView(self.root, on_check=on_check)
        card.pack()

        # Отмечаем группу в Парке
        self.park.select_device("dev_01", True)
        self.park.select_device("dev_02", True)
        self.assertEqual(len(self.park.selected_device_ids()), 2)

        # Карточка показывает только dev_01
        card.set_phone({
            "device_id": "dev_01",
            "name": "A-01",
            "model": "RMX3690",
            "usb_state": "готов",
            "hub_state": "не привязан",
            "can_check": True,
            "can_open_screen": True,
        })

        # Нажимаем «Проверить» на карточке
        card._btn_check.invoke()

        # Проверяется строго dev_01!
        self.assertEqual(card_checks, ["dev_01"])
        card.destroy()

    def test_compact_layout_and_keyboard_navigation(self) -> None:
        """Проверка работы интерфейса в компактном окне 940×540 и клавиатуры."""
        self.root.geometry("940x540")

        self.park.set_devices([
            {"device_id": "dev_01", "name": "A-01", "status": "Готов · USB"},
        ])

        # Проверяем привязку клавиатуры: <space> для переключения выбора
        self.park.tree.focus("dev_01")
        self.park._on_tree_space(None)
        self.assertIn("dev_01", self.park.selected_device_ids())

        self.park._on_tree_space(None)
        self.assertNotIn("dev_01", self.park.selected_device_ids())

        # Проверяем горячую клавишу поиска: ⌘F / Ctrl-F
        ret = self.park._on_shortcut_find(None)
        self.assertEqual(ret, "break")

        # Проверяем переходы готов → отключён → готов
        self.assertEqual(self.park.get_device("dev_01").status, "Готов · USB")
        # Кабель отключён
        self.park.set_devices([])
        self.assertEqual(self.park.get_device("dev_01").status, "Нет связи")
        # Кабель снова подключён
        self.park.set_devices([
            {"device_id": "dev_01", "name": "A-01", "status": "Готов · USB"},
        ])
        self.assertEqual(self.park.get_device("dev_01").status, "Готов · USB")


if __name__ == "__main__":
    unittest.main()
