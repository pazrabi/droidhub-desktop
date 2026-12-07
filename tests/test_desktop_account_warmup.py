"""Тесты сценария прогрева аккаунтов (single и pool, авто-вход, поведенческий цикл)."""

from __future__ import annotations

import json
import sqlite3
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import MagicMock, call, patch

from desktop.account_warmup import (
    ACCOUNT_NOT_ASSIGNED,
    APP_NOT_FOUND,
    POOL_EMPTY,
    POOL_FILE_NOT_FOUND,
    SINGLE_MODE_MULTIPLE_TARGETS,
    STEP_ACCOUNT_LOOKUP,
    STEP_APP_LAUNCH,
    STEP_AUTH,
    STEP_WARMUP,
    _ACTIVE_SINGLE_TARGETS,
    _extract_content_edit_texts,
    _find_action_button,
    _parse_account_line,
    _safe_sleep,
    resolve_account,
    run_account_warmup,
    run_vault_account_warmup,
)
from desktop.adb_client import DeviceInfo
from desktop.readiness_scenario import ProbeError, STEP_TRANSPORT
from desktop.run_history import get_run
from desktop.run_store import RunStore
from desktop.scenario_registry import SCENARIOS
from desktop.vault_store import VaultEntry



class TestAccountParsingAndResolution(unittest.TestCase):
    def setUp(self) -> None:
        _ACTIVE_SINGLE_TARGETS.clear()

    def test_parse_account_line_variants(self) -> None:
        # Комментарии и пустые строки
        self.assertEqual(_parse_account_line(""), (None, "", "", ""))
        self.assertEqual(_parse_account_line("   "), (None, "", "", ""))
        self.assertEqual(_parse_account_line("# коммент"), (None, "", "", ""))

        # login:password
        self.assertEqual(_parse_account_line("user@gmail.com:secret123"), (None, "user@gmail.com", "secret123", ""))
        # device:login:password
        self.assertEqual(_parse_account_line("R58M123:user2@gmail.com:pass456"), ("R58M123", "user2@gmail.com", "pass456", ""))
        # comma-separated
        self.assertEqual(_parse_account_line("R58M999,user3@gmail.com,pass789"), ("R58M999", "user3@gmail.com", "pass789", ""))
        # semicolon-separated
        self.assertEqual(_parse_account_line("user4@gmail.com;pass000"), (None, "user4@gmail.com", "pass000", ""))

    def test_single_mode_resolution_and_conflict_guard(self) -> None:
        # Одиночный режим для одного устройства
        acc = resolve_account("phone-1", mode="single", login="alice@test.com", password="pwd")
        self.assertEqual(acc.login, "alice@test.com")
        self.assertEqual(acc.password, "pwd")

        # Повторный вызов тем же устройством разрешен
        acc_repeat = resolve_account("phone-1", mode="single", login="alice@test.com", password="pwd")
        self.assertEqual(acc_repeat.login, "alice@test.com")

        # Попытка запустить второе устройство с тем же логином в single mode блокируется
        with self.assertRaises(ProbeError) as ctx:
            resolve_account("phone-2", mode="single", login="alice@test.com", password="pwd")
        self.assertEqual(ctx.exception.code, SINGLE_MODE_MULTIPLE_TARGETS)

    def test_pool_file_not_found(self) -> None:
        with self.assertRaises(ProbeError) as ctx:
            resolve_account("phone-1", mode="pool", accounts_pool="non_existent_accounts_file_123.txt")
        self.assertEqual(ctx.exception.code, POOL_FILE_NOT_FOUND)

    def test_pool_file_empty(self) -> None:
        with TemporaryDirectory() as temp_dir:
            empty_file = Path(temp_dir) / "empty.txt"
            empty_file.write_text("# only comments\n   \n", encoding="utf-8")
            with self.assertRaises(ProbeError) as ctx:
                resolve_account("phone-1", mode="pool", accounts_pool=str(empty_file))
            self.assertEqual(ctx.exception.code, POOL_EMPTY)

    def test_pool_explicit_and_dynamic_allocation(self) -> None:
        with TemporaryDirectory() as temp_dir:
            pool_file = Path(temp_dir) / "accounts.txt"
            pool_file.write_text(
                "R58M_VIP:vip@domain.com:vippass\n"
                "dyn1@domain.com:dynpass1\n"
                "dyn2@domain.com:dynpass2\n",
                encoding="utf-8",
            )

            # 1. VIP телефон с явной привязкой
            acc_vip = resolve_account("R58M_VIP", mode="pool", accounts_pool=str(pool_file))
            self.assertEqual(acc_vip.login, "vip@domain.com")

            # 2. Обычный телефон 1 берет dyn1
            acc_phone1 = resolve_account("phone-1", mode="pool", accounts_pool=str(pool_file))
            self.assertEqual(acc_phone1.login, "dyn1@domain.com")

            # 3. Обычный телефон 2 берет dyn2
            acc_phone2 = resolve_account("phone-2", mode="pool", accounts_pool=str(pool_file))
            self.assertEqual(acc_phone2.login, "dyn2@domain.com")

            # 4. Повторный запрос phone-1 возвращает тот же dyn1 из кэша назначений
            acc_phone1_repeat = resolve_account("phone-1", mode="pool", accounts_pool=str(pool_file))
            self.assertEqual(acc_phone1_repeat.login, "dyn1@domain.com")

            # 5. Третий обычный телефон исчерпывает пул
            with self.assertRaises(ProbeError) as ctx:
                resolve_account("phone-3", mode="pool", accounts_pool=str(pool_file))
            self.assertEqual(ctx.exception.code, ACCOUNT_NOT_ASSIGNED)


class TestEditTextXmlParser(unittest.TestCase):
    def test_extract_content_edit_texts_filters_browser_url_bar(self) -> None:
        sample_xml = """<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
        <hierarchy rotation="0">
            <node index="0" text="" class="android.widget.FrameLayout" bounds="[0,0][720,1448]">
                <!-- Адресная строка браузера (должна быть проигнорирована) -->
                <node index="0" text="google.com" resource-id="com.android.chrome:id/url_bar" class="android.widget.EditText" bounds="[112,64][424,176]" />
                <!-- Настоящие поля ввода формы авторизации -->
                <node index="1" text="Логин" class="android.widget.EditText" bounds="[100,500][620,620]" />
                <node index="2" text="Пароль" class="android.widget.EditText" bounds="[100,700][620,820]" />
            </node>
        </hierarchy>"""
        coords = _extract_content_edit_texts(sample_xml)
        self.assertEqual(len(coords), 2)
        self.assertEqual(coords[0], ((100 + 620) // 2, (500 + 620) // 2))
        self.assertEqual(coords[1], ((100 + 620) // 2, (700 + 820) // 2))

    def test_find_action_button(self) -> None:
        sample_xml = """<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
        <hierarchy rotation="0">
            <node index="0" text="" class="android.widget.FrameLayout" bounds="[0,0][720,1448]">
                <node index="1" text="Далее" class="android.widget.Button" bounds="[504,1392][680,1448]" />
            </node>
        </hierarchy>"""
        btn_coords = _find_action_button(sample_xml, ("Далее", "Next"))
        self.assertEqual(btn_coords, ((504 + 680) // 2, (1392 + 1448) // 2))

    def test_find_action_button_ignores_empty_content_desc_and_parses_real_minutemaid_xml(self) -> None:
        real_xml = """<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
        <hierarchy rotation="0">
            <node index="0" text="Вход" resource-id="" class="android.widget.TextView" bounds="[304,256][416,318]" />
            <node NAF="true" index="3" text="" resource-id="identifierId" class="android.widget.EditText" content-desc="" bounds="[50,626][670,736]" />
            <node index="0" text="Далее" resource-id="" class="android.widget.Button" content-desc="" enabled="true" bounds="[504,1392][680,1448]" />
        </hierarchy>"""
        self.assertEqual(_extract_content_edit_texts(real_xml, screen_h=1600), [(360, 681)])
        self.assertEqual(_find_action_button(real_xml, ("Далее", "Next")), (592, 1420))


class TestRunAccountWarmup(unittest.TestCase):
    def setUp(self) -> None:
        _ACTIVE_SINGLE_TARGETS.clear()
        self.probe = MagicMock()
        self.device = DeviceInfo(
            serial="phone-test",
            state="device",
            state_display="Готов",
            is_network=False,
            connection_type="USB",
            is_ready=True,
            usb_info="usb:1-1",
            transport_id="t-1",
        )
        self.probe.check_transport.return_value = self.device
        self._sleep_patcher = patch("desktop.account_warmup._safe_sleep", side_effect=lambda s, c: not c())
        self._sleep_patcher.start()

    def tearDown(self) -> None:
        self._sleep_patcher.stop()

    def test_cancelled_immediately(self) -> None:
        res = run_account_warmup(
            self.probe, "phone-test", cancelled=lambda: True,
        )
        self.assertEqual(res["status"], "cancelled")

    def test_transport_failure(self) -> None:
        self.probe.check_transport.side_effect = ProbeError("USB_DISCONNECTED")
        res = run_account_warmup(
            self.probe, "phone-test", cancelled=lambda: False,
        )
        self.assertEqual(res["status"], "failed")
        self.assertEqual(res["code"], "USB_DISCONNECTED")

    def test_successful_browser_warmup_single_mode(self) -> None:
        recorded_steps = []

        def on_step(entry: dict) -> None:
            recorded_steps.append(entry)

        res = run_account_warmup(
            self.probe,
            "phone-test",
            mode="single",
            login="user@test.org",
            password="mypassword",
            platform="browser",
            duration_cycles=2,
            cancelled=lambda: False,
            on_step=on_step,
        )

        self.assertEqual(res["status"], "succeeded")
        self.assertEqual(res["account"], "user@test.org")

        step_ids = [s["id"] for s in recorded_steps]
        self.assertIn(STEP_TRANSPORT, step_ids)
        self.assertIn(STEP_ACCOUNT_LOOKUP, step_ids)
        self.assertIn(STEP_APP_LAUNCH, step_ids)
        self.assertIn(STEP_AUTH, step_ids)
        self.assertIn(STEP_WARMUP, step_ids)

        # Проверяем, что были вызовы open_url, swipe, tap или key
        self.probe.open_url.assert_called()
        self.probe.input_swipe.assert_called()

    def test_social_app_not_installed(self) -> None:
        self.probe.package_installed.return_value = False

        res = run_account_warmup(
            self.probe,
            "phone-test",
            mode="single",
            login="user@test.org",
            password="mypassword",
            platform="youtube",
            cancelled=lambda: False,
        )

        self.assertEqual(res["status"], "failed")
        self.assertEqual(res["code"], APP_NOT_FOUND)

    def test_cancellation_during_warmup(self) -> None:
        cancel_state = {"cancelled": False}

        def mock_swipe(*args, **kwargs) -> None:
            # Отменяем после первого свайпа
            cancel_state["cancelled"] = True

        self.probe.input_swipe.side_effect = mock_swipe

        res = run_account_warmup(
            self.probe,
            "phone-test",
            mode="single",
            login="user@test.org",
            password="mypassword",
            platform="browser",
            duration_cycles=5,
            cancelled=lambda: cancel_state["cancelled"],
        )

        self.assertEqual(res["status"], "cancelled")
        self.assertEqual(res["step"], STEP_WARMUP)


if __name__ == "__main__":
    unittest.main()


class TestAccountRunJournal(unittest.TestCase):
    def test_vault_credentials_stay_in_handler_and_out_of_journal(self) -> None:
        entry_id = "a" * 32
        definition = SCENARIOS["account_warmup"]
        normalized = definition.normalize({"account_entry_id": entry_id})
        with self.assertRaises(ValueError):
            definition.normalize({"account_entry_id": entry_id, "password": "private-password"})
        with self.assertRaises(ValueError):
            definition.validate_targets(["phone-1", "phone-2"])

        with TemporaryDirectory() as temp:
            path = Path(temp) / "runs.sqlite3"
            with RunStore(path) as store:
                run_id = store.create_run(
                    scenario=definition.id, request_id="request", scenario_version=definition.version,
                    targets=["phone-1"], params=normalized,
                )
                with (
                    patch("desktop.account_warmup.VaultStore") as vault,
                    patch("desktop.account_warmup.run_account_warmup", return_value={
                        "status": "succeeded", "account": "private-login",
                    }) as handler,
                ):
                    vault.return_value.get.return_value = VaultEntry(
                        entry_id, 1, "google", "Test", login="private-login", password="private-password",
                    )
                    result = run_vault_account_warmup(
                        MagicMock(), "phone-1", cancelled=lambda: False, **normalized,
                    )
                self.assertEqual(result, {"status": "succeeded"})
                self.assertEqual(handler.call_args.kwargs["account_credentials"].password, "private-password")
                self.assertEqual(store.get_run(run_id)["params"], normalized)

            with sqlite3.connect(path) as connection:
                payload, = connection.execute("SELECT params FROM runs").fetchone()
                self.assertNotIn("private-", payload)
                connection.execute(
                    "UPDATE runs SET params = ? WHERE run_id = ?",
                    (json.dumps({**normalized, "login": "private-login", "password": "private-password"}), run_id),
                )
            self.assertEqual(get_run(path, run_id)["params"], normalized)


class TestWarmupChoicesAndUI(unittest.TestCase):
    def test_scenario_parameter_choices_and_describe(self) -> None:
        entry_id = "a" * 32
        definition = SCENARIOS["account_warmup"]
        platform_param = definition.parameters["platform"]
        self.assertIn("instagram", platform_param.choices or ())
        self.assertEqual(
            definition.normalize({"account_entry_id": entry_id, "platform": "instagram"})["platform"],
            "instagram",
        )
        with self.assertRaises(ValueError):
            definition.normalize({"account_entry_id": entry_id, "platform": "unknown_app"})

        described = definition.describe()["parameters"]
        self.assertIn("choices", described["platform"])
        self.assertIn("choices", described["required_country"])

    def test_scripts_view_renders_combobox_for_choices_and_keeps_readonly(self) -> None:
        import tkinter as tk
        from tkinter import ttk
        from desktop.scripts_view import ScriptsView

        try:
            root = tk.Tk()
        except tk.TclError:
            self.skipTest("Tk display unavailable")
        root.withdraw()
        try:
            view = ScriptsView(root, on_start_scenario=lambda *a, **kw: None)
            view.select_scenario("account_warmup")
            root.update_idletasks()

            controls = view._custom_controls
            comboboxes = [w for w in controls if isinstance(w, ttk.Combobox)]
            spinboxes = [w for w in controls if isinstance(w, ttk.Spinbox)]
            self.assertEqual(len(comboboxes), 2)
            self.assertEqual(len(spinboxes), 1)
            for cb in comboboxes:
                self.assertEqual(str(cb.cget("state")), "readonly")

            view.set_launch_pending(True)
            for cb in comboboxes:
                self.assertEqual(str(cb.cget("state")), "disabled")
            view.set_launch_pending(False)
            for cb in comboboxes:
                self.assertEqual(str(cb.cget("state")), "readonly")
        finally:
            root.destroy()

    def test_report_labels_and_probe_adb_path(self) -> None:
        from desktop.readiness_usb_probe import USBReadinessProbe
        from desktop.script_run_report import ERROR_DESCRIPTIONS, STEP_LABELS

        self.assertIn("network_preflight", STEP_LABELS)
        self.assertIn("NETWORK_COUNTRY_MISMATCH", ERROR_DESCRIPTIONS)
        probe = USBReadinessProbe("/tmp/fake-adb")
        self.assertEqual(probe.adb_path, "/tmp/fake-adb")
