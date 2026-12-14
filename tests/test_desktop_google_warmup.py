"""Тесты многодневного прогрева Google-аккаунта с привязкой к региону и обстановке."""

from __future__ import annotations

from datetime import datetime, timezone
import itertools
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import MagicMock, patch

from desktop.adb_client import DeviceInfo
from desktop.google_warmup import (
    ACCOUNT_MISMATCH,
    AUTH_CHALLENGE_REQUIRED,
    AUTH_NOT_CONFIRMED,
    ENV_MISMATCH,
    STEP_AUTH,
    STEP_ENV_CHECK,
    STEP_PLAN_CHECK,
    WARMUP_DAY_COOLDOWN,
    WARMUP_DEVICE_MISMATCH,
    WARMUP_REGION_LOCKED,
    GoogleWarmupPlanStore,
    _is_auth_foreground,
    _is_keyboard_active,
    _wait_and_dump_ui,
    dispatch_due_warmup_plans,
    get_day_rule,
    get_warmup_checkpoint,
    mark_warmup_checkpoint_resumed,
    run_google_warmup,
    run_phone_geo_setup,
)
from desktop.network_service import NetworkService
from desktop.network_store import NetworkStore, PhoneExitState
from desktop.readiness_scenario import ProbeError
from desktop.scenario_registry import SCENARIOS
from desktop.vault_store import VaultEntry
from desktop.warmup_helpers import (
    TelegramNotifier,
    detect_other_google_emails,
    extract_totp_secret,
    generate_totp_code,
    parse_google_accounts,
)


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
            if args == ["dumpsys", "account"]:
                return "  Account {name=us.user@gmail.com, type=com.google}\n"
            return ""

        self.probe.shell.side_effect = fake_shell

        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_US", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)

            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Main", login="us.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="US",
                    target_days=7,
                    session_minutes=1,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    notifier=tg,
                    cancelled=lambda: False,
                )

            self.assertEqual(res["status"], "succeeded", res)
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
            tg = MagicMock(spec=TelegramNotifier)

            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Main", login="us.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="US",
                    target_days=7,
                    session_minutes=1,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    notifier=tg,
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
            if args == ["dumpsys", "account"]:
                return "  Account {name=de.user@gmail.com, type=com.google}\n"
            return ""

        self.probe.shell.side_effect = fake_de_shell
        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_US", "DE")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "DE Main", login="de.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    self.probe,
                    "DEV_US",
                    account_entry_id=entry_id,
                    region="DE",
                    target_days=7,
                    session_minutes=1,
                    strict_env=True,
                    network_service=net_svc,
                    plan_store=plans,
                    notifier=tg,
                    cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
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
            self.assertEqual(len(comboboxes), 2)
            self.assertEqual(len(spinboxes), 1)
            self.assertEqual(len(checkbuttons), 3)
            self.assertNotIn("session_minutes", SCENARIOS["google_warmup"].parameters)
            self.assertEqual(SCENARIOS["google_warmup"].parameters["target_days"].maximum, 365)
        finally:
            root.destroy()


class TestWarmupHelpersAndGuards(unittest.TestCase):
    def test_totp_extraction_and_rfc6238_generation(self) -> None:
        notes = "Резервная почта: backup@mail.com\n2fa: JBSW Y3DP EHPK 3PXP JBSW Y3DP EHPK 3PXP\n"
        secret = extract_totp_secret(notes)
        self.assertEqual(secret, "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")
        assert secret is not None
        code = generate_totp_code(secret, for_time=1700000000.0)
        self.assertEqual(len(code), 6)
        self.assertTrue(code.isdigit())
        # RFC 6238 / 4226 известный вектор: ключ "12345678901234567890" (GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ) на t=59 -> 287082
        self.assertEqual(generate_totp_code("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", for_time=59.0), "287082")

    def test_google_account_and_email_detection(self) -> None:
        dumpsys_out = (
            "  Accounts: 2\n"
            "    Account {name=us.target@gmail.com, type=com.google}\n"
            "    Account {name=other@gmail.com, type=com.google}\n"
            "    Account {name=local, type=com.whatsapp}\n"
        )
        accounts = parse_google_accounts(dumpsys_out)
        self.assertEqual(accounts, ["us.target@gmail.com", "other@gmail.com"])
        xml = '<node text="Signed in as wrong.user@gmail.com" />'
        self.assertEqual(detect_other_google_emails(xml, "us.target@gmail.com"), ["wrong.user@gmail.com"])

    def test_telegram_notifier_uses_builtin_load_destination(self) -> None:
        fake_dest = MagicMock()
        with patch("desktop.warmup_helpers.load_destination", return_value=fake_dest) as loader:
            notifier = TelegramNotifier(enabled=True)
            loader.assert_called_once_with(allow_prompt=False)
            self.assertTrue(notifier.enabled)
            self.assertTrue(notifier.send("Тестовый алерт прогрева"))
            fake_dest.send.assert_called_once_with("Тестовый алерт прогрева")

        from desktop.telegram_notifications import TelegramError

        with patch("desktop.warmup_helpers.load_destination", side_effect=TelegramError("not configured")):
            disabled = TelegramNotifier(enabled=True)
            self.assertFalse(disabled.enabled)
            self.assertEqual(disabled.last_error, "not configured")
            self.assertFalse(disabled.send("Не должно падать"))

    def test_sign_in_with_2fa_and_account_verification(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_2FA", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True

        state = {"signed_in": False, "dump_step": 0}

        def fake_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return "America/New_York\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return "en-US\n"
            if args == ["wm", "size"]:
                return "Physical size: 1080x2400\n"
            if args == ["dumpsys", "account"]:
                if state["signed_in"]:
                    return "  Account {name=us.2fa@gmail.com, type=com.google}\n"
                return "  Accounts: 0\n"
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                state["dump_step"] += 1
                if state["dump_step"] == 1:
                    return '<node class="android.widget.EditText" bounds="[100,400][900,500]" />'
                if state["dump_step"] == 2:
                    return '<node text="Enter your password" class="android.widget.EditText" bounds="[100,400][900,500]" />'
                if state["dump_step"] == 3:
                    state["signed_in"] = True
                    return '<node text="Google Authenticator 6-digit code" class="android.widget.EditText" bounds="[100,400][900,500]" />'
                return '<node text="Signed in us.2fa@gmail.com" />'
            return ""

        probe.shell.side_effect = fake_shell
        entry_id = "e" * 32
        secret_32 = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"

        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_2FA", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._safe_sleep", side_effect=lambda s, c: not c()),
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US 2FA",
                    login="us.2fa@gmail.com", password="secret", notes=f"2fa: {secret_32}",
                )
                res = run_google_warmup(
                    probe, "DEV_2FA", account_entry_id=entry_id, region="US",
                    target_days=7, session_minutes=1, strict_env=True,
                    network_service=net_svc, plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
            # Убеждаемся, что 6-значный код 2FA был введён через input_text
            entered_texts = [c.args[1] for c in probe.input_text.call_args_list]
            self.assertIn("us.2fa@gmail.com", entered_texts)
            self.assertIn("secret", entered_texts)
            self.assertTrue(any(len(t) == 6 and t.isdigit() for t in entered_texts))

    def test_situational_ip_recovery_and_wrong_account_guard(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_GUARD", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True

        def fake_shell(device_id: str, args: list[str], **kwargs) -> str:
            if args == ["getprop", "persist.sys.timezone"]:
                return "America/New_York\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return "en-US\n"
            if args == ["wm", "size"]:
                return "Physical size: 1080x2400\n"
            if args == ["dumpsys", "account"]:
                return "  Account {name=us.ok@gmail.com, type=com.google}\n"
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return '<node text="Account us.ok@gmail.com" />'
            return ""

        probe.shell.side_effect = fake_shell
        entry_id = "f" * 32

        with TemporaryDirectory() as temp:
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            mock_net = MagicMock()
            # 1-й вызов (preflight): ОК; 2-й вызов (guard в прогреве): сбой IP; 3-й вызов: IP восстановился!
            mock_net.check_scenario_network_preflight.side_effect = [
                MagicMock(ok=True, country_code="US"),
                MagicMock(ok=False, country_code="RU"),
                MagicMock(ok=True, country_code="US"),
            ]
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._safe_sleep", side_effect=lambda s, c: not c()),
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Guard", login="us.ok@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    probe, "DEV_GUARD", account_entry_id=entry_id, region="US",
                    target_days=7, session_minutes=1, strict_env=True,
                    network_service=mock_net, plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
            sent_messages = " ".join(c.args[0] for c in tg.send.call_args_list)
            self.assertIn("Сбой/смена IP", sent_messages)
            self.assertIn("восстановлен", sent_messages)

    def test_day_rules_scale_automatically_through_day30_with_gmail_and_play_store(self) -> None:
        r7 = get_day_rule(7, 14)
        self.assertEqual(r7.session_minutes, 12)
        self.assertTrue(r7.visit_gmail)
        self.assertFalse(r7.visit_play_store)

        r15 = get_day_rule(15, 30)
        self.assertEqual(r15.phase, "long_term_retention")
        self.assertEqual(r15.session_minutes, 14)
        self.assertTrue(r15.visit_gmail)
        self.assertTrue(r15.visit_play_store)

    def test_plan_pause_cancel_and_auto_dispatch(self) -> None:
        from datetime import timedelta

        with TemporaryDirectory() as temp:
            journal = Path(temp) / "script-runs.sqlite3"
            plans_file = Path(temp) / "google_warmup_plans.json"
            store = GoogleWarmupPlanStore(plans_file)
            entry_id = "1" * 32
            saved = store.record_session(
                entry_id,
                device_id="DEV_AUTO",
                region="US",
                target_days=14,
                day=1,
                phase="day1_init",
                already_completed=False,
                auth_route="android_settings",
                strict_env=True,
                tg_notify=True,
                today="2026-12-01",
            )
            self.assertTrue(saved["auto_continue"])
            self.assertFalse(saved["paused"])
            self.assertTrue(saved["next_session_at"])

            # До наступления next_session_at план не считается готовым к автозапуску
            due_early = store.due_plans(now=datetime(2026, 12, 1, 15, 0, tzinfo=timezone.utc))
            self.assertEqual(due_early, [])

            # После next_session_at план готов
            future_time = datetime.fromisoformat(saved["next_session_at"]) + timedelta(minutes=5)
            due_ready = store.due_plans(now=future_time)
            self.assertEqual(len(due_ready), 1)

            # На паузе не запускается автоматически
            store.set_paused(entry_id, paused=True)
            self.assertEqual(store.due_plans(now=future_time), [])
            store.set_paused(entry_id, paused=False)

            launched = []

            def fake_starter(j_path, serials, **kwargs):
                launched.append((serials, kwargs))
                return "run-auto-day-2"

            ids = dispatch_due_warmup_plans(
                journal,
                adb_path="/tmp/adb",
                ready_devices={"DEV_AUTO": ("t-99", "inst-1")},
                plans_path=plans_file,
                now=future_time,
                starter=fake_starter,
            )
            self.assertEqual(ids, ["run-auto-day-2"])
            self.assertEqual(launched[0][0], ["DEV_AUTO"])
            self.assertEqual(launched[0][1]["scenario"], "google_warmup")
            self.assertEqual(launched[0][1]["account_entry_id"], entry_id)
            self.assertEqual(launched[0][1]["target_days"], 14)

            # Отсутствующий экземпляр ADB не вызывает starter и возвращает явную причину
            missing_errors: dict[str, str] = {}
            missing_ids = dispatch_due_warmup_plans(
                journal,
                adb_path="/tmp/adb",
                ready_devices={"DEV_AUTO": ("t-99", None)},
                plans_path=plans_file,
                now=future_time,
                starter=fake_starter,
                errors_out=missing_errors,
            )
            self.assertEqual(missing_ids, [])
            self.assertIn("DEV_AUTO", missing_errors)

            # Отмена убирает план из незавершённых и позволяет сразу начать новый план с дня 1
            store.cancel_plan(entry_id)
            self.assertEqual(store.unfinished(), [])
            restart_day, restart_rule, restart_done = store.prepare_session(
                entry_id, device_id="DEV_OTHER", region="DE", target_days=7, today="2026-12-01",
            )
            self.assertEqual((restart_day, restart_rule.phase, restart_done), (1, "day1_init", False))

    def test_wait_and_dump_ui_skips_loading_spinner_and_detects_keyboard(self) -> None:
        probe = MagicMock()
        dumps = iter([
            '<node text="Checking info..." />',
            '<node class="android.widget.EditText" bounds="[100,400][900,500]" />',
        ])

        def fake_shell(_dev, args, **_kwargs):
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return next(dumps)
            if args == ["dumpsys", "input_method"]:
                return "mInputShown=true\n"
            return ""

        probe.shell.side_effect = fake_shell
        with patch("desktop.google_warmup._safe_sleep", return_value=True):
            xml = _wait_and_dump_ui(probe, "DEV1", "t-1", cancelled=lambda: False, timeout=5.0)
        self.assertIn("EditText", xml)
        self.assertTrue(_is_keyboard_active(probe, "DEV1", "t-1"))

    def test_challenge_on_password_screen_raises_auth_challenge_required(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_CAP", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True
        dumps = iter([
            '<node class="android.widget.EditText" bounds="[100,400][900,500]" />',
            '<node text="Type the text you hear or see CAPTCHA" />',
        ])

        def fake_shell(_dev, args, **_kwargs):
            if args == ["getprop", "persist.sys.timezone"]:
                return "America/New_York\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return "en-US\n"
            if args == ["wm", "size"]:
                return "Physical size: 1080x2400\n"
            if args == ["dumpsys", "account"]:
                return "  Accounts: 0\n"
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return next(dumps, "")
            return ""

        probe.shell.side_effect = fake_shell
        entry_id = "2" * 32
        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_CAP", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._HUMAN_CHECKPOINT_TIMEOUT_SECONDS", 0.0),
                patch("desktop.google_warmup._safe_sleep", return_value=True),
                patch("desktop.account_warmup._safe_sleep", return_value=True),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Captcha", login="cap@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    probe, "DEV_CAP", account_entry_id=entry_id, region="US",
                    target_days=7, strict_env=True, network_service=net_svc,
                    plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "failed")
            self.assertEqual(res["step"], STEP_AUTH)
            self.assertEqual(res["code"], AUTH_CHALLENGE_REQUIRED)

    def test_wait_and_dump_ui_waits_for_minutemaid_webview_and_blocks_searchlite_focus(self) -> None:
        probe = MagicMock()
        dumps = iter([
            '<hierarchy><node text="Проверка…" class="android.widget.TextView" /><node class="android.widget.ProgressBar" /></hierarchy>',
            '<hierarchy><node class="android.webkit.WebView" package="com.google.android.gms" /></hierarchy>',
            '<hierarchy><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /><node resource-id="identifierId" class="android.widget.EditText" content-desc="" bounds="[50,626][670,736]" /></hierarchy>',
        ])

        def fake_shell(_dev, args, **_kwargs):
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return next(dumps)
            if args == ["dumpsys", "window", "displays"]:
                return "  mCurrentFocus=Window{7ef4722 u0 com.google.android.apps.searchlite/GoogleAppGlobalSearchImplicitGatewayInternal}"
            return ""

        probe.shell.side_effect = fake_shell
        with patch("desktop.google_warmup._safe_sleep", return_value=True):
            xml = _wait_and_dump_ui(probe, "DEV1", "t-1", cancelled=lambda: False, timeout=10.0, screen_h=1600)
        self.assertIn("identifierId", xml)
        self.assertFalse(_is_auth_foreground(probe, "DEV1", "t-1", "android_settings"))

    def test_captcha_pause_resumes_directly_into_password_without_restarting(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_RESUME", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True

        state = {"signed_in": False, "dump_step": 0, "am_starts": 0}
        real_captcha_xml = (
            '<hierarchy><node text="Подтвердите свою личность" />'
            '<node text="Докажите, что вы не робот" />'
            '<node resource-id="recaptcha-anchor" class="android.widget.CheckBox" bounds="[74,792][130,850]" />'
            '<node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>'
        )

        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_RESUME", "US")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            checkpoint_seen = []

            def fake_shell(_dev, args, **_kwargs):
                if args[:2] == ["am", "start"]:
                    state["am_starts"] += 1
                    return "Complete"
                if args == ["getprop", "persist.sys.timezone"]:
                    return "America/New_York\n"
                if args == ["settings", "get", "system", "system_locales"]:
                    return "en-US\n"
                if args == ["wm", "size"]:
                    return "Physical size: 720x1600\n"
                if args == ["dumpsys", "account"]:
                    if state["signed_in"]:
                        return "  Account {name=us.resume@gmail.com, type=com.google}\n"
                    return "  Accounts: 0\n"
                if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                    state["dump_step"] += 1
                    if state["dump_step"] == 1:
                        return '<hierarchy><node resource-id="identifierId" class="android.widget.EditText" bounds="[50,626][670,736]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>'
                    if state["dump_step"] == 2:
                        return real_captcha_xml
                    if state["dump_step"] == 3:
                        cp = get_warmup_checkpoint("DEV_RESUME", base_dir=Path(temp))
                        if cp is not None:
                            checkpoint_seen.append(cp)
                        return real_captcha_xml
                    if state["dump_step"] == 4:
                        return '<hierarchy><node text="Enter your password" class="android.widget.EditText" bounds="[50,626][670,736]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>'
                    state["signed_in"] = True
                    return '<hierarchy><node text="Signed in" /></hierarchy>'
                return ""

            probe.shell.side_effect = fake_shell
            entry_id = "3" * 32
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.account_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "US Resume", login="us.resume@gmail.com", password="secret-pass",
                )
                res = run_google_warmup(
                    probe, "DEV_RESUME", account_entry_id=entry_id, region="US",
                    target_days=7, strict_env=True, network_service=net_svc,
                    plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
            self.assertEqual(state["am_starts"], 1)
            self.assertEqual(len(checkpoint_seen), 1)
            self.assertEqual(checkpoint_seen[0]["reason"], "challenge")
            self.assertIsNone(get_warmup_checkpoint("DEV_RESUME", base_dir=Path(temp)))
            entered_texts = [c.args[1] for c in probe.input_text.call_args_list]
            self.assertEqual(entered_texts, ["us.resume@gmail.com", "secret-pass"])
            self.assertTrue(any("Пауза" in c.args[0] or "капча" in c.args[0] for c in tg.send.call_args_list))

    def test_checkpoint_resume_button_in_script_run_report(self) -> None:
        import tkinter as tk
        from desktop.script_run_report import ScriptRunReport

        try:
            root = tk.Tk()
        except tk.TclError:
            self.skipTest("Tk display unavailable")
        root.withdraw()
        try:
            resumed_devices = []
            with TemporaryDirectory() as temp:
                base = Path(temp)
                from desktop.google_warmup import write_warmup_checkpoint

                write_warmup_checkpoint(
                    "DEV_UI", account_login="u@gmail.com", reason="challenge",
                    code=AUTH_CHALLENGE_REQUIRED, message="Пройдите капчу", base_dir=base,
                )
                self.assertIsNotNone(get_warmup_checkpoint("DEV_UI", base_dir=base))
                self.assertTrue(mark_warmup_checkpoint_resumed("DEV_UI", base_dir=base))

                report = ScriptRunReport(
                    root,
                    on_retry=lambda _d: None,
                    on_new_run=None,
                    on_resume_checkpoint=resumed_devices.append,
                )
                report.render({
                    "run_id": "run-paused",
                    "scenario": "google_warmup",
                    "status": "running",
                    "params": {},
                    "targets": [{
                        "device_id": "DEV_UI",
                        "status": "running",
                        "warmup_checkpoint": {"message": "Пройдите капчу на телефоне"},
                        "result": {"last_ok_step": "app_launch", "steps": []},
                    }],
                }, {})
                buttons = []

                def collect_buttons(widget):
                    for child in widget.winfo_children():
                        if isinstance(child, tk.Widget) and child.winfo_class() == "TButton":
                            buttons.append(child)
                        collect_buttons(child)

                collect_buttons(report)
                resume_btns = [b for b in buttons if "Продолжить" in str(b.cget("text"))]
                self.assertEqual(len(resume_btns), 1)
                resume_btns[0].invoke()
                self.assertEqual(resumed_devices, ["DEV_UI"])
        finally:
            root.destroy()

    def test_already_signed_device_switches_wrong_browser_account_via_chooser(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_SWITCH", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True

        dumps = iter([
            '<hierarchy><node text="Google Chrome" /></hierarchy>',
            '<hierarchy><node text="other.user@gmail.com" bounds="[100,300][600,380]" /></hierarchy>',
            '<hierarchy><node text="Choose an account" /><node text="target.user@gmail.com" clickable="true" bounds="[100,500][600,600]" /></hierarchy>',
            '<hierarchy><node text="target.user@gmail.com" /></hierarchy>',
            '<hierarchy><node text="Google Account target.user@gmail.com" /></hierarchy>',
        ])

        def fake_shell(_dev, args, **_kwargs):
            if args == ["getprop", "persist.sys.timezone"]:
                return "Europe/Berlin\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return "de-DE\n"
            if args == ["wm", "size"]:
                return "Physical size: 720x1600\n"
            if args == ["dumpsys", "account"]:
                return (
                    "  Account {name=other.user@gmail.com, type=com.google}\n"
                    "  Account {name=target.user@gmail.com, type=com.google}\n"
                )
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return next(dumps, '<hierarchy><node text="target.user@gmail.com" /></hierarchy>')
            return ""

        probe.shell.side_effect = fake_shell
        entry_id = "4" * 32
        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_SWITCH", "DE")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            tg = MagicMock(spec=TelegramNotifier)
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.account_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.google_warmup.time.monotonic", side_effect=itertools.chain([0.0], itertools.repeat(9999.0))),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "DE Switch", login="target.user@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    probe, "DEV_SWITCH", account_entry_id=entry_id, region="DE",
                    target_days=7, strict_env=True, network_service=net_svc,
                    plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
            opened_urls = [c.args[1] for c in probe.open_url.call_args_list]
            self.assertTrue(any("AccountChooser" in u for u in opened_urls))
            # Нажат целевой аккаунт в AccountChooser (центр [100,500][600,600] -> (350, 550))
            taps = [(c.args[1], c.args[2]) for c in probe.input_tap.call_args_list]
            self.assertIn((350, 550), taps)

    def test_select_target_account_in_app_taps_matching_email(self) -> None:
        from desktop.google_warmup import _select_target_account_in_app

        probe = MagicMock()
        probe.shell.return_value = (
            '<hierarchy><node text="Выберите аккаунт" />'
            '<node text="de.app@gmail.com" bounds="[80,600][640,700]" /></hierarchy>'
        )
        with patch("desktop.google_warmup._safe_sleep", return_value=True):
            _select_target_account_in_app(probe, "DEV1", "t-1", "de.app@gmail.com", cancelled=lambda: False)
        probe.input_tap.assert_called_once_with("DEV1", 360, 650, timeout=6.0, expected_transport_id="t-1")

    def test_reconcile_usb_input_button_in_script_run_report(self) -> None:
        import tkinter as tk
        from desktop.script_run_report import ScriptRunReport

        try:
            root = tk.Tk()
        except tk.TclError:
            self.skipTest("Tk display unavailable")
        root.withdraw()
        try:
            reconciled = []
            report = ScriptRunReport(
                root,
                on_retry=lambda _d: None,
                on_new_run=None,
                on_reconcile_input=reconciled.append,
            )
            report.render({
                "run_id": "run-unknown",
                "scenario": "google_warmup",
                "status": "failed",
                "params": {},
                "targets": [{
                    "device_id": "DEV_REC",
                    "status": "failed",
                    "result": {
                        "code": "INPUT_OUTCOME_UNKNOWN",
                        "step": "warmup",
                        "safe_retry": False,
                        "steps": [],
                    },
                }],
            }, {})
            buttons = []

            def collect_buttons(widget):
                for child in widget.winfo_children():
                    if isinstance(child, tk.Widget) and child.winfo_class() == "TButton":
                        buttons.append(child)
                    collect_buttons(child)

            collect_buttons(report)
            unlock_btns = [b for b in buttons if "разблокировать USB" in str(b.cget("text"))]
            self.assertEqual(len(unlock_btns), 1)
            unlock_btns[0].invoke()
            self.assertEqual(reconciled, ["DEV_REC"])
        finally:
            root.destroy()

    def test_eu_and_uk_profiles_have_adult_topics_and_consent_dma_handlers(self) -> None:
        from desktop.google_warmup import REGION_PROFILES, _dismiss_eu_consent_or_dma, _is_age_verification_screen

        for code in ("DE", "NL", "GB", "FR", "PL", "BG"):
            prof = REGION_PROFILES[code]
            self.assertGreaterEqual(len(prof.search_topics), 6, code)
            self.assertGreaterEqual(len(prof.youtube_topics), 4, code)
            self.assertGreaterEqual(len(prof.maps_queries), 4, code)

        self.assertTrue(_is_age_verification_screen('<hierarchy><node text="Alter bestätigen 18+" /></hierarchy>'))
        self.assertTrue(_is_age_verification_screen('<hierarchy><node text="Veuillez vérifier votre âge" /></hierarchy>'))
        self.assertTrue(_is_age_verification_screen('<hierarchy><node text="Confirm you are an adult" /></hierarchy>'))
        self.assertFalse(_is_age_verification_screen('<hierarchy><node text="ETF Sparplan Vergleich" /></hierarchy>'))

        probe = MagicMock()
        dumps = iter([
            '<hierarchy><node text="Bevor Sie zu Google weitergehen" /><node text="Alle akzeptieren" bounds="[100,800][500,900]" /></hierarchy>',
            '<hierarchy><node text="Verknüpfte Google-Dienste" /><node text="Alle Dienste verknüpfen" bounds="[120,900][520,1000]" /></hierarchy>',
            '<hierarchy><node text="Нормальная выдача без баннера" /></hierarchy>',
        ])
        probe.shell.side_effect = lambda _d, args, **_kw: next(dumps, "") if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"] else ""
        with patch("desktop.google_warmup._safe_sleep", return_value=True):
            tapped = _dismiss_eu_consent_or_dma(probe, "DEV1", "t-1", cancelled=lambda: False)
        self.assertTrue(tapped)
        self.assertEqual(
            [(c.args[1], c.args[2]) for c in probe.input_tap.call_args_list],
            [(300, 850), (320, 950)],
        )

    def test_day4_eu_warmup_searches_adult_youtube_topics(self) -> None:
        probe = MagicMock()
        probe.adb_path = "/tmp/adb"
        probe.check_transport.return_value = DeviceInfo(
            serial="DEV_EU4", state="device", state_display="Готов",
            is_network=False, connection_type="USB", is_ready=True,
            usb_info="usb:1-1", transport_id="t-1",
        )
        probe.package_installed.return_value = True

        def fake_shell(_dev, args, **_kwargs):
            if args == ["getprop", "persist.sys.timezone"]:
                return "Europe/Berlin\n"
            if args == ["settings", "get", "system", "system_locales"]:
                return "de-DE\n"
            if args == ["wm", "size"]:
                return "Physical size: 720x1600\n"
            if args == ["dumpsys", "account"]:
                return "  Account {name=adult.de@gmail.com, type=com.google}\n"
            if args[:2] == ["cat", "/data/local/tmp/window_dump.xml"]:
                return '<hierarchy><node text="adult.de@gmail.com" /></hierarchy>'
            return ""

        probe.shell.side_effect = fake_shell
        entry_id = "9" * 32
        with TemporaryDirectory() as temp:
            net_svc = _make_network_service(temp, "DEV_EU4", "DE")
            plans = GoogleWarmupPlanStore(Path(temp) / "plans.json")
            for d in range(1, 4):
                plans.record_session(
                    entry_id, device_id="DEV_EU4", region="DE", target_days=7,
                    day=d, phase="search_and_news", already_completed=False,
                    today=f"2026-12-0{d}",
                )
            tg = MagicMock(spec=TelegramNotifier)
            # Первые проверки session_deadline < deadline, затем завершаем цикл после 1 круга
            ticks = itertools.chain([0.0] * 10, itertools.repeat(99999.0))
            with (
                patch("desktop.google_warmup.VaultStore") as vault,
                patch("desktop.google_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.account_warmup._safe_sleep", side_effect=lambda _s, c: not c()),
                patch("desktop.google_warmup.time.monotonic", side_effect=ticks),
            ):
                vault.return_value.get.return_value = VaultEntry(
                    entry_id, 1, "google", "DE Adult Day 4", login="adult.de@gmail.com", password="secret",
                )
                res = run_google_warmup(
                    probe, "DEV_EU4", account_entry_id=entry_id, region="DE",
                    target_days=7, strict_env=True, force_session=True,
                    network_service=net_svc, plan_store=plans, notifier=tg, cancelled=lambda: False,
                )
            self.assertEqual(res["status"], "succeeded", res)
            opened_urls = [c.args[1] for c in probe.open_url.call_args_list]
            self.assertTrue(any("youtube.com/results?search_query=" in u for u in opened_urls), opened_urls)
            self.assertFalse(any("%2B" in u for u in opened_urls), opened_urls)


if __name__ == "__main__":
    unittest.main()
