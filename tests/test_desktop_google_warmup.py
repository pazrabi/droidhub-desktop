"""Тесты многодневного прогрева Google-аккаунта с привязкой к региону и обстановке."""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import MagicMock, patch

from desktop.adb_client import DeviceInfo
from desktop.google_warmup import (
    ENV_MISMATCH,
    STEP_ENV_CHECK,
    STEP_PLAN_CHECK,
    WARMUP_DAY_COOLDOWN,
    WARMUP_DEVICE_MISMATCH,
    WARMUP_REGION_LOCKED,
    GoogleWarmupPlanStore,
    get_day_rule,
    run_google_warmup,
    run_phone_geo_setup,
)
from desktop.network_service import NetworkService
from desktop.network_store import NetworkStore, PhoneExitState
from desktop.readiness_scenario import ProbeError
from desktop.scenario_registry import SCENARIOS
from desktop.vault_store import VaultEntry


def _make_network_service(temp_dir: str, serial: str, country: str) -> NetworkService:
    store = NetworkStore(Path(temp_dir) / "network.json")
    store.save_exit_state(
        PhoneExitState(
            serial=serial,
            exit_ip="198.51.100.10",
            country_code=country,
            checked_at=datetime.now(timezone.utc).isoformat(),
            probe_method="adb_curl:ipinfo",
        )
    )
    return NetworkService(store=store)


class TestGoogleWarmupRulesAndPlan(unittest.TestCase):
    def test_day_rules_progress_from_init_to_trust_building(self) -> None:
        r1 = get_day_rule(1, 7)
        self.assertEqual(r1.phase, "day1_init")
        self.assertTrue(r1.require_login_flow)
        self.assertFalse(r1.visit_news)

        r2 = get_day_rule(2, 7)
        self.assertEqual(r2.phase, "search_and_news")
        self.assertFalse(r2.require_login_flow)
        self.assertTrue(r2.visit_news)
        self.assertFalse(r2.visit_youtube)

        r4 = get_day_rule(4, 7)
        self.assertEqual(r4.phase, "multi_service")
        self.assertTrue(r4.visit_youtube)
        self.assertTrue(r4.visit_maps)

        r7 = get_day_rule(7, 7)
        self.assertEqual(r7.phase, "trust_building")
        self.assertEqual(r7.search_count, 6)

    def test_plan_store_enforces_cooldown_region_lock_and_device_binding(self) -> None:
        with TemporaryDirectory() as temp:
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            entry_id = "a" * 32

            day, rule, done = plans.prepare_session(
                entry_id, device_id="DEV1", region="US", target_days=7, today="2026-12-01",
            )
            self.assertEqual((day, rule.phase, done), (1, "day1_init", False))

            saved = plans.record_session(
                entry_id, device_id="DEV1", region="US", target_days=7,
                day=1, phase="day1_init", already_completed=False, today="2026-12-01",
            )
            self.assertEqual(saved["completed_days"], 1)
            self.assertEqual(saved["status"], "active")

            # Повторный запуск в тот же день блокируется правилом отлеги
            with self.assertRaises(ProbeError) as ctx:
                plans.prepare_session(
                    entry_id, device_id="DEV1", region="US", target_days=7, today="2026-12-01",
                )
            self.assertEqual(ctx.exception.code, WARMUP_DAY_COOLDOWN)

            # Смена региона на BG для начатого US-аккаунта блокируется
            with self.assertRaises(ProbeError) as ctx_reg:
                plans.prepare_session(
                    entry_id, device_id="DEV1", region="BG", target_days=7, today="2026-12-02",
                )
            self.assertEqual(ctx_reg.exception.code, WARMUP_REGION_LOCKED)

            # Смена телефона блокируется
            with self.assertRaises(ProbeError) as ctx_dev:
                plans.prepare_session(
                    entry_id, device_id="DEV2", region="US", target_days=7, today="2026-12-02",
                )
            self.assertEqual(ctx_dev.exception.code, WARMUP_DEVICE_MISMATCH)

            # На следующий день переходим ко дню 2
            day2, rule2, done2 = plans.prepare_session(
                entry_id, device_id="DEV1", region="US", target_days=7, today="2026-12-02",
            )
            self.assertEqual((day2, rule2.phase, done2), (2, "search_and_news", False))

            # force_session=True позволяет прогнать день в тот же календарный день для теста
            day2_force, _, _ = plans.prepare_session(
                entry_id, device_id="DEV1", region="US", target_days=7, force_session=True, today="2026-12-01",
            )
            self.assertEqual(day2_force, 2)


class TestRunGoogleWarmup(unittest.TestCase):
    def setUp(self) -> None:
        self.probe = MagicMock()
        self.probe.adb_path = "/tmp/adb"
        self.probe.check_transport.return_value = DeviceInfo(
            serial="DEV_US",
            state="device",
            state_display="Готов",
            is_network=False,
            connection_type="USB",
            is_ready=True,
            usb_info="usb:1-1",
            transport_id="t-1",
        )
        self.probe.package_installed.return_value = True
        self._sleep_patcher = patch("desktop.google_warmup._safe_sleep", side_effect=lambda s, c: not c())
        self._sleep_patcher.start()
        self._auth_sleep_patcher = patch("desktop.account_warmup._safe_sleep", side_effect=lambda s, c: not c())
        self._auth_sleep_patcher.start()

    def tearDown(self) -> None:
        self._sleep_patcher.stop()
        self._auth_sleep_patcher.stop()

    def test_google_warmup_us_checks_env_and_records_day1(self) -> None:
        entry_id = "b" * 32

        def fake_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return "America/New_York\n"
            if args == ["getprop", "persist.sys.locale"]:
                return "en-US\n"
            if args == ["wm", "size"]:
                return "Physical size: 1080x2400\n"
            return ""

        self.probe.shell.side_effect = fake_shell

        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_US", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")

            with patch("desktop.google_warmup.VaultStore") as vault:
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Main", login="us.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="US",
                    target_days=7,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    cancelled=lambda: False,
                )

            self.assertEqual(res["status"], "succeeded")
            self.assertNotIn("account", res)
            plan = plans.get(entry_id)
            self.assertIsNotNone(plan)
            assert plan is not None
            self.assertEqual(plan["completed_days"], 1)
            self.assertEqual(plan["region"], "US")

            # Проверяем, что поисковые запросы уходили с американскими параметрами hl=en&gl=us
            urls = [call.args[1] for call in self.probe.open_url.call_args_list]
            self.assertTrue(any("hl=en&gl=us" in u for u in urls))

    def test_strict_env_blocks_russian_phone_for_us_warmup(self) -> None:
        entry_id = "c" * 32

        def fake_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return "Europe/Moscow\n"
            if args == ["getprop", "persist.sys.locale"]:
                return "ru-RU\n"
            return ""

        self.probe.shell.side_effect = fake_shell

        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_US", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")

            with patch("desktop.google_warmup.VaultStore") as vault:
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Main", login="us.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="US",
                    target_days=7,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    cancelled=lambda: False,
                )

            self.assertEqual(res["status"], "failed")
            self.assertEqual(res["step"], STEP_ENV_CHECK)
            self.assertEqual(res["code"], ENV_MISMATCH)

    def test_registry_and_ui_dropdowns_for_google_warmup(self) -> None:
        definition = SCENARIOS["google_warmup"]
        self.assertEqual(definition.parameters["region"].choices, ("US", "BG", "DE", "NL", "GB", "FR", "PL", "TR", "CA"))
        self.assertEqual(definition.parameters["target_days"].default, 7)

        # Проверяем, что Германия (DE) корректно проходит с немецкой обстановкой и hl=de&gl=de
        entry_id = "d" * 32

        def fake_de_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return "Europe/Berlin\n"
            if args == ["getprop", "persist.sys.locale"]:
                return "de-DE\n"
            if args == ["wm", "size"]:
                return "Physical size: 1080x2400\n"
            return ""

        self.probe.shell.side_effect = fake_de_shell
        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_US", "DE")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            with patch("desktop.google_warmup.VaultStore") as vault:
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "DE Main", login="de.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="DE",
                    target_days=7,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded")
            urls = [call.args[1] for call in self.probe.open_url.call_args_list]
            self.assertTrue(any("hl=de&gl=de" in u for u in urls))

    def test_phone_geo_setup_updates_timezone_locale_and_time_format(self) -> None:
        state = {"tz": "Europe/Moscow", "locale": "ru-RU", "fmt": "24"}

        def dynamic_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return state["tz"] + "\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return state["locale"] + "\n"
            if args[:3] == ["cmd", "alarm", "set-timezone"]:
                state["tz"] = args[3]
            if args[:4] == ["settings", "put", "system", "system_locales"]:
                state["locale"] = args[4]
            if args[:4] == ["settings", "put", "system", "time_12_24"]:
                state["fmt"] = args[4]
            return ""

        self.probe.shell.side_effect = dynamic_shell
        res = run_phone_geo_setup(
            self.probe, "DEV_US", region="US", check_network=False, cancelled=lambda: False,
        )
        self.assertEqual(res["status"], "succeeded")
        self.assertEqual(state["tz"], "America/New_York")
        self.assertEqual(state["locale"], "en-US")
        self.assertEqual(state["fmt"], "12")
        self.assertIn("phone_geo_setup", SCENARIOS)
        self.assertIsNone(SCENARIOS["phone_geo_setup"].max_targets)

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
            view.select_scenario("google_warmup")
            root.update_idletasks()
            comboboxes = [w for w in view._custom_controls if isinstance(w, ttk.Combobox)]
            spinboxes = [w for w in view._custom_controls if isinstance(w, ttk.Spinbox)]
            checkbuttons = [w for w in view._custom_controls if isinstance(w, ttk.Checkbutton)]
            self.assertEqual(len(comboboxes), 1)
            self.assertEqual(len(spinboxes), 1)
            self.assertEqual(len(checkbuttons), 2)
        finally:
            root.destroy()


if __name__ == "__main__":
    unittest.main()
