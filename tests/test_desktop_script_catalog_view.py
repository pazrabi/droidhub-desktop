"""Тесты автономного Tk/ttk компонента каталога скриптов ScriptCatalogView."""

from __future__ import annotations

import os
import subprocess
import tkinter as tk
from typing import Any
import unittest
from unittest.mock import patch

from desktop.script_catalog_view import (
    DEFAULT_CARDS,
    PHONE_DIAGNOSTICS_ID,
    ScriptCard,
    ScriptCatalogRegistry,
    ScriptCatalogView,
    _normalize_card,
)


EXAMPLE_CARD = ScriptCard(id="device_check", title="Тестовый сценарий", description="Проверка устройства")


class TestScriptCatalogRegistry(unittest.TestCase):
    """Тесты реестра карточек сценариев, порядка и валидации ID."""

    def test_default_cards_order_and_ids(self) -> None:
        card, app_card, warmup_card, google_card, geo_card = DEFAULT_CARDS
        self.assertEqual(card.id, PHONE_DIAGNOSTICS_ID)
        self.assertEqual(app_card.id, "package_check")
        self.assertEqual(warmup_card.id, "account_warmup")
        self.assertEqual(google_card.id, "google_warmup")
        self.assertEqual(geo_card.id, "phone_geo_setup")
        self.assertEqual(card.title, "Диагностика телефона")
        self.assertIn("Android", card.description)
        self.assertIn("USB", card.description)
        self.assertEqual(ScriptCatalogRegistry().get_cards(), DEFAULT_CARDS)

    def test_registry_extension_via_extra_cards(self) -> None:
        """Реестр расширяется через keyword-only параметр extra_cards."""
        extra = [
            ScriptCard(
                id="custom_backup",
                title="Резервная копия",
                description="Создание бэкапа данных приложений",
            )
        ]
        registry = ScriptCatalogRegistry(extra_cards=extra)
        self.assertEqual(len(registry), len(DEFAULT_CARDS) + 1)
        self.assertEqual(
            [c.id for c in registry.get_cards()],
            [*(card.id for card in DEFAULT_CARDS), "custom_backup"],
        )
        self.assertTrue(registry.has_id("custom_backup"))
        self.assertEqual(registry.get("custom_backup"), extra[0])

    def test_registry_extension_via_extra_scripts(self) -> None:
        """Реестр расширяется через keyword-only параметр extra_scripts."""
        extra = [
            {
                "id": "cleaner",
                "title": "Очистка кэша",
                "description": "Удаление временных файлов устройств",
            }
        ]
        registry = ScriptCatalogRegistry(extra_scripts=extra)
        self.assertEqual(len(registry), len(DEFAULT_CARDS) + 1)
        card = registry.get("cleaner")
        self.assertIsNotNone(card)
        assert card is not None
        self.assertEqual(card.id, "cleaner")
        self.assertEqual(card.title, "Очистка кэша")
        self.assertEqual(card.description, "Удаление временных файлов устройств")

    def test_registry_custom_initial_cards(self) -> None:
        """Передача cards заменяет список по умолчанию."""
        custom = [
            ScriptCard(id="task_a", title="Сценарий A", description="Описание A"),
            ScriptCard(id="task_b", title="Сценарий B", description="Описание B"),
        ]
        registry = ScriptCatalogRegistry(cards=custom)
        self.assertEqual([c.id for c in registry], ["task_a", "task_b"])

    def test_registry_duplicate_id_raises_value_error(self) -> None:
        """Регистрация карточки с существующим ID вызывает ValueError."""
        registry = ScriptCatalogRegistry()
        # Дубликат встроенного ID
        with self.assertRaises(ValueError) as ctx:
            registry.register(
                ScriptCard(id=PHONE_DIAGNOSTICS_ID, title="Дубликат", description="Тест")
            )
        self.assertIn(PHONE_DIAGNOSTICS_ID, str(ctx.exception))

        # Дубликат при инициализации через extra_cards
        with self.assertRaises(ValueError):
            ScriptCatalogRegistry(
                extra_cards=[
                    ScriptCard(id=PHONE_DIAGNOSTICS_ID, title="Дубликат", description="Тест")
                ]
            )

        # Дубликат внутри кастомного списка
        with self.assertRaises(ValueError):
            ScriptCatalogRegistry(
                cards=[
                    ScriptCard(id="unique1", title="1", description="1"),
                    ScriptCard(id="unique1", title="1 dup", description="1 dup"),
                ]
            )

    def test_card_validation_empty_id_or_title(self) -> None:
        """Невалидный ID или заголовок вызывают ValueError."""
        with self.assertRaises(ValueError):
            ScriptCard(id="", title="Заголовок", description="Описание")
        with self.assertRaises(ValueError):
            ScriptCard(id="   ", title="Заголовок", description="Описание")
        with self.assertRaises(ValueError):
            ScriptCard(id="id1", title="", description="Описание")
        with self.assertRaises(ValueError):
            ScriptCard(id="id1", title="  ", description="Описание")
        with self.assertRaises(ValueError):
            ScriptCard(id="id1", title="Заголовок", description=123)  # type: ignore

    def test_normalize_card_formats(self) -> None:
        """Поддержка нормализации словарей и кортежей."""
        c1 = _normalize_card({"id": "d1", "title": "T1", "description": "D1"})
        self.assertEqual(c1, ScriptCard(id="d1", title="T1", description="D1"))

        c2 = _normalize_card(("d2", "T2", "D2"))
        self.assertEqual(c2, ScriptCard(id="d2", title="T2", description="D2"))

        with self.assertRaises(TypeError):
            _normalize_card(12345)  # type: ignore

    def test_registry_iteration_and_indexing(self) -> None:
        """Проверка интерфейса последовательности в реестре."""
        registry = ScriptCatalogRegistry()
        self.assertEqual(registry[0].id, PHONE_DIAGNOSTICS_ID)
        self.assertEqual(list(registry), list(DEFAULT_CARDS))


class TestScriptCatalogViewUI(unittest.TestCase):
    """Тесты пользовательского интерфейса ScriptCatalogView в среде с графическим дисплеем."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графический дисплей Tk недоступен") from exc
        cls.addClassCleanup(cls.root.destroy)
        cls.root.geometry("940x540")
        cls.root.update_idletasks()
        cls.root.focus_force()

    def setUp(self) -> None:
        self.opened_ids: list[str] = []

    def tearDown(self) -> None:
        for widget in self.root.winfo_children():
            widget.destroy()

    def _on_open_callback(self, script_id: str) -> None:
        self.opened_ids.append(script_id)

    def test_invalid_on_open_raises_type_error(self) -> None:
        """Передача невызываемого on_open вызывает TypeError."""
        with self.assertRaises(TypeError):
            ScriptCatalogView(self.root, on_open="not_a_callable")  # type: ignore

    def test_ui_default_cards_and_order(self) -> None:
        view = ScriptCatalogView(self.root, on_open=self._on_open_callback)
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        self.assertEqual(view.cards, DEFAULT_CARDS)
        self.assertIsNotNone(view.get_button(PHONE_DIAGNOSTICS_ID))
        self.assertIsNotNone(view.get_card_frame(PHONE_DIAGNOSTICS_ID))

    def test_ui_extension_via_extra_cards(self) -> None:
        """Виджет поддерживает добавление карточек через extra_cards и extra_scripts."""
        extra = [
            ScriptCard(
                id="custom_runner",
                title="Тестовый раннер",
                description="Запуск дополнительных проверок",
            )
        ]
        view = ScriptCatalogView(
            self.root,
            on_open=self._on_open_callback,
            extra_cards=extra,
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        self.assertEqual(len(view.cards), len(DEFAULT_CARDS) + 1)
        self.assertIsNotNone(view.get_button("custom_runner"))

    def test_ui_duplicate_id_raises_error(self) -> None:
        """Передача дубликата ID через extra_cards в виджет вызывает ValueError."""
        with self.assertRaises(ValueError):
            ScriptCatalogView(
                self.root,
                on_open=self._on_open_callback,
                extra_cards=[
                    ScriptCard(id=PHONE_DIAGNOSTICS_ID, title="Дубликат", description="Тест")
                ],
            )

    @patch("subprocess.run")
    @patch("subprocess.Popen")
    @patch("os.system")
    def test_single_event_on_button_click_no_command_executed(
        self,
        mock_system: Any,
        mock_popen: Any,
        mock_run: Any,
    ) -> None:
        """Клик по кнопке вызывает on_open ровно один раз без запуска системных команд."""
        view = ScriptCatalogView(
            self.root, on_open=self._on_open_callback, cards=(EXAMPLE_CARD, DEFAULT_CARDS[0]),
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        btn_example = view.get_button(EXAMPLE_CARD.id)
        assert btn_example is not None
        btn_example.invoke()
        self.assertEqual(self.opened_ids, [EXAMPLE_CARD.id])
        self.assertEqual(view.last_opened_id, EXAMPLE_CARD.id)

        btn_diag = view.get_button(PHONE_DIAGNOSTICS_ID)
        assert btn_diag is not None
        btn_diag.invoke()
        self.assertEqual(self.opened_ids, [EXAMPLE_CARD.id, PHONE_DIAGNOSTICS_ID])
        self.assertEqual(view.last_opened_id, PHONE_DIAGNOSTICS_ID)

        # Проверка, что компонент не запускает системных процессов
        mock_system.assert_not_called()
        mock_popen.assert_not_called()
        mock_run.assert_not_called()

    def test_single_event_on_card_body_click(self) -> None:
        """Клик по телу карточки вызывает on_open ровно один раз."""
        view = ScriptCatalogView(self.root, on_open=self._on_open_callback)
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        frame_diag = view.get_card_frame(PHONE_DIAGNOSTICS_ID)
        assert frame_diag is not None
        frame_diag.event_generate("<Button-1>")
        self.root.update()

        self.assertEqual(self.opened_ids, [PHONE_DIAGNOSTICS_ID])
        self.assertEqual(view.last_opened_id, PHONE_DIAGNOSTICS_ID)

    def test_single_event_on_key_press(self) -> None:
        """Активация по клавишам Return, KP_Enter, Space вызывает on_open ровно один раз."""
        view = ScriptCatalogView(
            self.root, on_open=self._on_open_callback, cards=(EXAMPLE_CARD, DEFAULT_CARDS[0]),
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        btn_example = view.get_button(EXAMPLE_CARD.id)
        assert btn_example is not None
        btn_example.focus_force()
        self.root.update()

        btn_example.event_generate("<Return>")
        self.root.update()
        self.assertEqual(self.opened_ids, [EXAMPLE_CARD.id])

        btn_diag = view.get_button(PHONE_DIAGNOSTICS_ID)
        assert btn_diag is not None
        btn_diag.focus_force()
        self.root.update()

        btn_diag.event_generate("<KP_Enter>")
        self.root.update()
        self.assertEqual(self.opened_ids, [EXAMPLE_CARD.id, PHONE_DIAGNOSTICS_ID])

        # Space key
        btn_diag.event_generate("<KeyPress-space>")
        btn_diag.event_generate("<KeyRelease-space>")
        self.root.update()
        self.assertEqual(
            self.opened_ids,
            [EXAMPLE_CARD.id, PHONE_DIAGNOSTICS_ID, PHONE_DIAGNOSTICS_ID],
        )

    def test_keyboard_navigation_between_cards(self) -> None:
        """Стрелки вправо/вниз и влево/вверх перемещают фокус между карточками."""
        view = ScriptCatalogView(
            self.root, on_open=self._on_open_callback, cards=(EXAMPLE_CARD, DEFAULT_CARDS[0]),
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        btn_example = view.get_button(EXAMPLE_CARD.id)
        btn_diag = view.get_button(PHONE_DIAGNOSTICS_ID)
        assert btn_example is not None
        assert btn_diag is not None

        # Начальный фокус на первой карточке
        btn_example.focus_force()
        self.root.update()

        # Стрелка вправо -> фокус на второй карточке
        btn_example.event_generate("<Right>")
        self.root.update()
        self.assertEqual(view.focused_card_id, PHONE_DIAGNOSTICS_ID)
        self.assertEqual(self.root.focus_get(), btn_diag)

        # Стрелка влево -> возврат к первой карточке
        btn_diag.event_generate("<Left>")
        self.root.update()
        self.assertEqual(view.focused_card_id, EXAMPLE_CARD.id)
        self.assertEqual(self.root.focus_get(), btn_example)

        # Home / End
        btn_example.event_generate("<End>")
        self.root.update()
        self.assertEqual(view.focused_card_id, PHONE_DIAGNOSTICS_ID)

        btn_diag.event_generate("<Home>")
        self.root.update()
        self.assertEqual(view.focused_card_id, EXAMPLE_CARD.id)

    def test_show_catalog_focus_restoration(self) -> None:
        """show_catalog() восстанавливает фокус на карточке, из которой была открыта панель."""
        view = ScriptCatalogView(
            self.root, on_open=self._on_open_callback, cards=(EXAMPLE_CARD, DEFAULT_CARDS[0]),
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        btn_example = view.get_button(EXAMPLE_CARD.id)
        btn_diag = view.get_button(PHONE_DIAGNOSTICS_ID)
        assert btn_example is not None
        assert btn_diag is not None

        # Начальный возврат к каталогу фокусирует первую карточку
        focused = view.show_catalog()
        self.root.update()
        self.assertEqual(focused, EXAMPLE_CARD.id)
        self.assertEqual(view.focused_card_id, EXAMPLE_CARD.id)
        self.assertEqual(self.root.focus_get(), btn_example)

        # Пользователь открывает вторую карточку
        btn_diag.invoke()
        self.assertEqual(view.last_opened_id, PHONE_DIAGNOSTICS_ID)

        # Симуляция скрытия каталога и возврата из панели сценария
        view.pack_forget()
        self.root.update()

        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        # Вызов show_catalog() возвращает фокус на phone_diagnostics
        restored = view.show_catalog()
        self.root.update()
        self.assertEqual(restored, PHONE_DIAGNOSTICS_ID)
        self.assertEqual(view.focused_card_id, PHONE_DIAGNOSTICS_ID)
        self.assertEqual(self.root.focus_get(), btn_diag)

        # Явный вызов show_catalog с другим ID
        explicit = view.show_catalog(EXAMPLE_CARD.id)
        self.root.update()
        self.assertEqual(explicit, EXAMPLE_CARD.id)
        self.assertEqual(view.focused_card_id, EXAMPLE_CARD.id)
        self.assertEqual(self.root.focus_get(), btn_example)

    def test_compact_layout_on_940x540_no_clipping(self) -> None:
        """Компонент компактно располагается на 940x540 без обрезания карточек."""
        self.root.geometry("940x540")
        view = ScriptCatalogView(
            self.root, on_open=self._on_open_callback, cards=(EXAMPLE_CARD, DEFAULT_CARDS[0]),
        )
        view.pack(fill=tk.BOTH, expand=True)
        self.root.update()

        f_example = view.get_card_frame(EXAMPLE_CARD.id)
        f_diag = view.get_card_frame(PHONE_DIAGNOSTICS_ID)
        assert f_example is not None
        assert f_diag is not None

        # Размеры карточек не нулевые и вписываются в окно
        self.assertGreater(f_example.winfo_width(), 200)
        self.assertGreater(f_example.winfo_height(), 80)
        self.assertGreater(f_diag.winfo_width(), 200)
        self.assertGreater(f_diag.winfo_height(), 80)

        # Координаты нижних границ карточек строго внутри высоты 540
        example_bottom = f_example.winfo_y() + f_example.winfo_height()
        diag_bottom = f_diag.winfo_y() + f_diag.winfo_height()
        self.assertLess(example_bottom, 540)
        self.assertLess(diag_bottom, 540)


if __name__ == "__main__":
    unittest.main()
