"""
Вкладка визуального управления автопилотом накрутки просмотров (AutopilotPanel).

Предоставляет полноценный графический интерфейс для запуска поведенческих сценариев:
- Выбор платформы: YouTube Shorts, TikTok, Instagram Reels.
- Ввод ссылки на видео (с кнопкой вставки из буфера).
- Настройка целевого времени просмотра (с вариацией 75-130%).
- Настройка вероятности лайка (0-100%).
- Антифрод: случайная Jitter-задержка, размытие органической лентой, детекция капчи.
- Мультиаккаунтинг: выбор рабочего профиля Android (user_id).
- Выбор целевых USB-устройств из списка подключенных.
- Мониторинг в реальном времени: прогресс-бар, сводные счетчики, интерактивная таблица статусов каждого телефона и консольный лог событий.
- Безопасная остановка кампании в один клик.
"""

from __future__ import annotations

import asyncio
import logging
import random
import re
import shlex
import subprocess
import threading
import time
import tkinter as tk
from tkinter import ttk, messagebox
from typing import Any, Callable

from desktop.adb_client import AdbClient, DeviceInfo
from desktop.process_flags import NO_CONSOLE
from desktop.theme import (
    BACKGROUND,
    BORDER,
    MUTED,
    SURFACE,
    TEXT,
    ACCENT,
    DANGER,
    WARNING,
    INFO,
)
from hub.automation.social_worker import (
    CaptchaDetectedError,
    PLATFORM_PACKAGES,
    SocialCampaignWorker,
    SocialWorkerError,
)
from hub.devices.profiles import list_work_profiles
from hub.devices.transport import BaseDeviceDriver

logger = logging.getLogger("droidhub.autopilot_panel")


class LocalUsbDeviceDriver(BaseDeviceDriver):
    """Локальный драйвер прямого управления физическим USB-устройством через adb."""

    def __init__(self, serial: str, adb_path: str = "adb") -> None:
        super().__init__(serial)
        self.serial = serial
        self.adb_path = adb_path

    @property
    def transport_name(self) -> str:
        return "usb"

    async def is_available(self) -> bool:
        return True

    async def screenshot(self, max_width: int = 540) -> tuple[bytes, int, int]:
        return b"", 0, 0

    async def battery(self) -> dict[str, Any]:
        return {"battery": 100, "temperature": 25.0, "charging": True, "transport": "usb"}

    async def tap(self, x: int, y: int, actor: str = "driver") -> None:
        await self.shell(f"input tap {x} {y}")

    async def swipe(self, x1: int, y1: int, x2: int, y2: int, duration_ms: int = 300, actor: str = "driver") -> None:
        await self.shell(f"input swipe {x1} {y1} {x2} {y2} {duration_ms}")

    async def press_key(self, key: str, actor: str = "driver") -> None:
        await self.shell(f"input keyevent {key}")

    async def type_text(self, text: str, actor: str = "driver") -> None:
        escaped = text.replace(" ", "%s").replace("'", "\\'").replace('"', '\\"')
        await self.shell(f"input text {escaped}")

    async def open_url(self, url: str, package: str = "", user_id: int = 0, actor: str = "driver") -> None:
        cmd_parts = ["am", "start"]
        if user_id > 0:
            cmd_parts.extend(["--user", str(user_id)])
        cmd_parts.extend(["-a", "android.intent.action.VIEW", "-d", url])
        if package:
            cmd_parts.append(package)
        await self.shell(" ".join(cmd_parts))

    async def open_app(self, package: str, actor: str = "driver") -> None:
        await self.shell(f"monkey -p {package} 1")

    async def shell(self, command: str) -> str:
        cmd = [self.adb_path, "-s", self.serial, "shell", *shlex.split(command)]
        proc = await asyncio.create_subprocess_exec(
            *cmd,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            **NO_CONSOLE,
        )
        stdout, stderr = await proc.communicate()
        return stdout.decode(errors="replace")


class AutopilotPanel(ttk.Frame):
    """Вкладка управления автопилотом накрутки просмотров в Desktop."""

    def __init__(
        self,
        parent: tk.Misc,
        adb_client: AdbClient | None = None,
        get_devices_fn: Callable[[], list[DeviceInfo]] | None = None,
        on_back: Callable[[], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.adb_client = adb_client or AdbClient()
        self.get_devices_fn = get_devices_fn
        self._on_back = on_back

        # Флаги состояния кампании
        self._is_running = False
        self._stop_event = threading.Event()
        self._campaign_thread: threading.Thread | None = None

        # Переменные формы
        self.var_platform = tk.StringVar(value="youtube")
        self.var_url = tk.StringVar(value="")
        self.var_duration = tk.IntVar(value=35)
        self.var_like_prob = tk.IntVar(value=30)
        self.var_use_jitter = tk.BooleanVar(value=True)
        self.var_organic_warmup = tk.BooleanVar(value=True)
        self.var_check_captcha = tk.BooleanVar(value=True)
        self.var_user_id = tk.IntVar(value=0)

        # Выбранные чекбоксами серийные номера
        self.device_check_vars: dict[str, tk.BooleanVar] = {}

        self._create_widgets()

    def _create_widgets(self) -> None:
        # Верхний заголовок
        header = ttk.Frame(self, padding=(16, 12))
        header.pack(fill=tk.X, side=tk.TOP)

        if self._on_back is not None:
            ttk.Button(
                header,
                text="← В Парк",
                style="Quiet.TButton",
                command=self._on_back,
            ).pack(side=tk.RIGHT, padx=(8, 0))
            self.bind("<Escape>", lambda _e: self._on_back(), add="+")

        title_box = ttk.Frame(header)
        title_box.pack(side=tk.LEFT)

        lbl_title = ttk.Label(
            title_box,
            text="🤖 Автопилот накрутки просмотров",
            font=("Helvetica", 15, "bold"),
            foreground=TEXT,
        )
        lbl_title.pack(anchor=tk.W)

        lbl_sub = ttk.Label(
            title_box,
            text="Поведенческий алгоритм естественного прогрева соцсетей с защитой от банов",
            font=("Helvetica", 11),
            foreground=MUTED,
        )
        lbl_sub.pack(anchor=tk.W, pady=(2, 0))

        self.lbl_main_status = ttk.Label(
            header,
            text="● Готов к запуску",
            font=("Helvetica", 11, "bold"),
            foreground="#22c55e",
        )
        self.lbl_main_status.pack(side=tk.RIGHT, padx=10)

        sep = ttk.Separator(self, orient=tk.HORIZONTAL)
        sep.pack(fill=tk.X, padx=16, pady=(0, 10))

        # Основная рабочая область (две колонки)
        main_body = ttk.Frame(self, padding=(16, 0, 16, 16))
        main_body.pack(fill=tk.BOTH, expand=True)

        # ЛЕВАЯ КОЛОНКА: Настройки кампании
        left_col = ttk.Frame(main_body, width=420)
        left_col.pack(side=tk.LEFT, fill=tk.BOTH, padx=(0, 15))
        left_col.pack_propagate(False)

        # Секция 1: Платформа
        lbl_sec1 = ttk.Label(left_col, text="1. Выберите платформу", font=("Helvetica", 12, "bold"))
        lbl_sec1.pack(anchor=tk.W, pady=(0, 6))

        p_frame = ttk.Frame(left_col)
        p_frame.pack(fill=tk.X, pady=(0, 12))
        ttk.Radiobutton(p_frame, text="YouTube Shorts", variable=self.var_platform, value="youtube").pack(side=tk.LEFT, padx=(0, 12))
        ttk.Radiobutton(p_frame, text="TikTok", variable=self.var_platform, value="tiktok").pack(side=tk.LEFT, padx=(0, 12))
        ttk.Radiobutton(p_frame, text="Instagram Reels", variable=self.var_platform, value="instagram").pack(side=tk.LEFT)

        # Секция 2: Ссылка на видео
        lbl_sec2 = ttk.Label(left_col, text="2. Ссылка на ролик (URL)", font=("Helvetica", 12, "bold"))
        lbl_sec2.pack(anchor=tk.W, pady=(0, 6))

        url_box = ttk.Frame(left_col)
        url_box.pack(fill=tk.X, pady=(0, 12))
        self.entry_url = ttk.Entry(url_box, textvariable=self.var_url, font=("Helvetica", 11))
        self.entry_url.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 6))
        ttk.Button(url_box, text="Вставить 📋", command=self._paste_clipboard).pack(side=tk.RIGHT)

        # Секция 3: Длительность просмотра
        lbl_sec3 = ttk.Label(left_col, text="3. Время просмотра ролика", font=("Helvetica", 12, "bold"))
        lbl_sec3.pack(anchor=tk.W, pady=(0, 4))

        self.lbl_dur_val = ttk.Label(left_col, text="Целевое время: 35 сек (вариация 26–45 сек)", font=("Helvetica", 10), foreground=MUTED)
        self.lbl_dur_val.pack(anchor=tk.W, pady=(0, 4))

        slider_dur = ttk.Scale(left_col, from_=10, to=180, variable=self.var_duration, command=self._on_dur_change)
        slider_dur.pack(fill=tk.X, pady=(0, 12))

        # Секция 4: Вероятность лайка
        lbl_sec4 = ttk.Label(left_col, text="4. Случайный лайк (двойной тап)", font=("Helvetica", 12, "bold"))
        lbl_sec4.pack(anchor=tk.W, pady=(0, 4))

        self.lbl_like_val = ttk.Label(left_col, text="Вероятность лайка: 30%", font=("Helvetica", 10), foreground=MUTED)
        self.lbl_like_val.pack(anchor=tk.W, pady=(0, 4))

        slider_like = ttk.Scale(left_col, from_=0, to=100, variable=self.var_like_prob, command=self._on_like_change)
        slider_like.pack(fill=tk.X, pady=(0, 12))

        # Секция 5: Антифрод и поведение
        lbl_sec5 = ttk.Label(left_col, text="5. Антифрод и защита от банов", font=("Helvetica", 12, "bold"))
        lbl_sec5.pack(anchor=tk.W, pady=(0, 6))

        chk_jitter = ttk.Checkbutton(left_col, text="Случайная Jitter-пауза перед стартом (2–12 сек)", variable=self.var_use_jitter)
        chk_jitter.pack(anchor=tk.W, pady=2)

        chk_warmup = ttk.Checkbutton(left_col, text="Размытие ленты: 2–3 свайпа в рекомендации после ролика", variable=self.var_organic_warmup)
        chk_warmup.pack(anchor=tk.W, pady=2)

        chk_captcha = ttk.Checkbutton(left_col, text="Автодетекция капчи и блокировок", variable=self.var_check_captcha)
        chk_captcha.pack(anchor=tk.W, pady=(2, 12))

        # Секция 6: Профиль Android (Мультиаккаунтинг)
        lbl_sec6 = ttk.Label(left_col, text="6. Профиль Android (User ID)", font=("Helvetica", 12, "bold"))
        lbl_sec6.pack(anchor=tk.W, pady=(0, 4))

        user_box = ttk.Frame(left_col)
        user_box.pack(fill=tk.X, pady=(0, 16))
        ttk.Label(user_box, text="ID пользователя:").pack(side=tk.LEFT, padx=(0, 6))
        self.spn_user = ttk.Spinbox(user_box, from_=0, to=99, width=5, textvariable=self.var_user_id)
        self.spn_user.pack(side=tk.LEFT, padx=(0, 10))
        ttk.Label(user_box, text="(0 = Основной аккаунт)", font=("Helvetica", 10), foreground=MUTED).pack(side=tk.LEFT)

        # Кнопки запуска и остановки
        btn_box = ttk.Frame(left_col)
        btn_box.pack(fill=tk.X, pady=(10, 0))

        self.btn_start = tk.Button(
            btn_box,
            text="▶ Запустить автопилот",
            font=("Helvetica", 12, "bold"),
            bg="#10b981",
            fg="#ffffff",
            activebackground="#059669",
            activeforeground="#ffffff",
            bd=0,
            padx=16,
            pady=8,
            cursor="hand2",
            command=self._on_start_campaign,
        )
        self.btn_start.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 6))

        self.btn_stop = tk.Button(
            btn_box,
            text="⏹ Остановить",
            font=("Helvetica", 12, "bold"),
            bg="#374151",
            fg="#9ca3af",
            activebackground="#ef4444",
            activeforeground="#ffffff",
            bd=0,
            padx=14,
            pady=8,
            state=tk.DISABLED,
            command=self._on_stop_campaign,
        )
        self.btn_stop.pack(side=tk.RIGHT)

        # ПРАВАЯ КОЛОНКА: Устройства, Прогресс и Живой мониторинг
        right_col = ttk.Frame(main_body)
        right_col.pack(side=tk.RIGHT, fill=tk.BOTH, expand=True)

        # 1. Выбор устройств
        dev_header = ttk.Frame(right_col)
        dev_header.pack(fill=tk.X, pady=(0, 6))
        ttk.Label(dev_header, text="Телефоны для запуска:", font=("Helvetica", 12, "bold")).pack(side=tk.LEFT)

        ttk.Button(dev_header, text="Все телефоны", command=self._select_all_devices).pack(side=tk.RIGHT, padx=2)
        ttk.Button(dev_header, text="Снять выбор", command=self._deselect_all_devices).pack(side=tk.RIGHT, padx=2)
        ttk.Button(dev_header, text="Обновить ↺", command=self.refresh_devices).pack(side=tk.RIGHT, padx=2)

        self.dev_list_frame = ttk.Frame(right_col, padding=6)
        self.dev_list_frame.pack(fill=tk.X, pady=(0, 10))

        # 2. Метрики кампании
        stats_frame = ttk.Frame(right_col, padding=8)
        stats_frame.pack(fill=tk.X, pady=(0, 6))

        self.lbl_stat_total = ttk.Label(stats_frame, text="Устройств: 0", font=("Helvetica", 11, "bold"))
        self.lbl_stat_total.pack(side=tk.LEFT, expand=True)

        self.lbl_stat_success = ttk.Label(stats_frame, text="Успешно: 0", font=("Helvetica", 11, "bold"), foreground="#22c55e")
        self.lbl_stat_success.pack(side=tk.LEFT, expand=True)

        self.lbl_stat_likes = ttk.Label(stats_frame, text="Лайков: 0", font=("Helvetica", 11, "bold"), foreground="#ec4899")
        self.lbl_stat_likes.pack(side=tk.LEFT, expand=True)

        self.lbl_stat_captcha = ttk.Label(stats_frame, text="Капч/Ошибок: 0", font=("Helvetica", 11, "bold"), foreground="#eab308")
        self.lbl_stat_captcha.pack(side=tk.LEFT, expand=True)

        self.progressbar = ttk.Progressbar(right_col, mode="determinate")
        self.progressbar.pack(fill=tk.X, pady=(0, 10))

        # 3. Таблица мониторинга устройств
        lbl_tbl = ttk.Label(right_col, text="Мониторинг прогресса в реальном времени:", font=("Helvetica", 11, "bold"))
        lbl_tbl.pack(anchor=tk.W, pady=(0, 4))

        tbl_frame = ttk.Frame(right_col)
        tbl_frame.pack(fill=tk.BOTH, expand=True, pady=(0, 10))

        columns = ("serial", "status", "action", "time", "like", "result")
        self.tree = ttk.Treeview(tbl_frame, columns=columns, show="headings", height=6)
        self.tree.heading("serial", text="Устройство")
        self.tree.heading("status", text="Статус")
        self.tree.heading("action", text="Текущее действие")
        self.tree.heading("time", text="Просмотр")
        self.tree.heading("like", text="Лайк")
        self.tree.heading("result", text="Итог")

        self.tree.column("serial", width=140, anchor=tk.W)
        self.tree.column("status", width=90, anchor=tk.CENTER)
        self.tree.column("action", width=180, anchor=tk.W)
        self.tree.column("time", width=90, anchor=tk.CENTER)
        self.tree.column("like", width=60, anchor=tk.CENTER)
        self.tree.column("result", width=80, anchor=tk.CENTER)

        tree_scroll = ttk.Scrollbar(tbl_frame, orient=tk.VERTICAL, command=self.tree.yview)
        self.tree.configure(yscrollcommand=tree_scroll.set)
        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        tree_scroll.pack(side=tk.RIGHT, fill=tk.Y)

        # 4. Лог кампании
        log_head = ttk.Frame(right_col)
        log_head.pack(fill=tk.X, pady=(0, 2))
        ttk.Label(log_head, text="Журнал событий кампании:", font=("Helvetica", 10, "bold"), foreground=MUTED).pack(side=tk.LEFT)
        ttk.Button(log_head, text="Очистить лог", command=self._clear_log).pack(side=tk.RIGHT)

        self.txt_log = tk.Text(
            right_col,
            height=6,
            bg=SURFACE,
            fg=TEXT,
            insertbackground=TEXT,
            font=("Menlo", 10),
            wrap=tk.WORD,
            bd=1,
            relief=tk.FLAT,
        )
        self.txt_log.pack(fill=tk.BOTH, expand=True)

        self.refresh_devices()

    def _paste_clipboard(self) -> None:
        try:
            content = self.clipboard_get().strip()
            if content:
                self.var_url.set(content)
        except Exception:
            pass

    def _on_dur_change(self, val: Any) -> None:
        secs = int(float(val))
        min_v = int(secs * 0.75)
        max_v = int(secs * 1.30)
        self.lbl_dur_val.config(text=f"Целевое время: {secs} сек (вариация {min_v}–{max_v} сек)")

    def _on_like_change(self, val: Any) -> None:
        pct = int(float(val))
        self.lbl_like_val.config(text=f"Вероятность лайка: {pct}%")

    def _log(self, text: str) -> None:
        now_str = time.strftime("%H:%M:%S")
        self.txt_log.insert(tk.END, f"[{now_str}] {text}\n")
        self.txt_log.see(tk.END)

    def _clear_log(self) -> None:
        self.txt_log.delete("1.0", tk.END)

    def refresh_devices(self) -> None:
        """Обновляет чекбоксы подключенных устройств."""
        selected = {serial for serial, var in self.device_check_vars.items() if var.get()}
        self.device_check_vars.clear()
        for widget in self.dev_list_frame.winfo_children():
            widget.destroy()

        devices: list[DeviceInfo] = []
        if callable(self.get_devices_fn):
            devices = self.get_devices_fn()
        elif hasattr(self.adb_client, "list_devices"):
            try:
                devices = self.adb_client.list_devices()
            except Exception:
                devices = []

        # Оставляем только физические готовые устройства
        ready_usb = [d for d in devices if getattr(d, "is_ready", False) and not getattr(d, "is_network", False)]

        if not ready_usb:
            lbl_none = ttk.Label(
                self.dev_list_frame,
                text="Нет подключенных USB-устройств. Подключите телефоны кабелем к Mac.",
                foreground=MUTED,
                font=("Helvetica", 10, "italic"),
            )
            lbl_none.pack(anchor=tk.W, pady=4)
            return

        for d in ready_usb:
            var = tk.BooleanVar(master=self, value=d.serial in selected)
            self.device_check_vars[d.serial] = var
            dev_title = getattr(d, "model", None) or d.serial
            chk = ttk.Checkbutton(
                self.dev_list_frame,
                text=f"{dev_title} ({d.serial[-6:]})",
                variable=var,
            )
            chk.pack(side=tk.LEFT, padx=(0, 12), pady=2)

    def _select_all_devices(self) -> None:
        for var in self.device_check_vars.values():
            var.set(True)

    def _deselect_all_devices(self) -> None:
        for var in self.device_check_vars.values():
            var.set(False)

    def _on_start_campaign(self) -> None:
        """Валидирует форму и запускает фоновую кампанию."""
        url = self.var_url.get().strip()
        if not url or not url.startswith("http"):
            messagebox.showwarning("Ошибка ввода", "Укажите корректную ссылку на ролик (https://...).", parent=self)
            return

        selected_serials = [s for s, var in self.device_check_vars.items() if var.get()]
        if not selected_serials:
            messagebox.showwarning("Нет устройств", "Выберите хотя бы один подключенный телефон.", parent=self)
            return

        self._is_running = True
        self._stop_event.clear()

        self.btn_start.config(state=tk.DISABLED, bg="#374151")
        self.btn_stop.config(state=tk.NORMAL, bg="#ef4444", fg="#ffffff")
        self.lbl_main_status.config(text=f"● Кампания запущена ({len(selected_serials)} устройств)", foreground="#38bdf8")

        # Очистка таблицы
        for item in self.tree.get_children():
            self.tree.delete(item)

        for s in selected_serials:
            self.tree.insert("", tk.END, iid=s, values=(s[-8:], "Ожидание", "Подготовка...", "0s", "—", "В процессе"))

        self.progressbar.config(value=0, maximum=len(selected_serials))
        self.lbl_stat_total.config(text=f"Устройств: {len(selected_serials)}")
        self.lbl_stat_success.config(text="Успешно: 0")
        self.lbl_stat_likes.config(text="Лайков: 0")
        self.lbl_stat_captcha.config(text="Капч/Ошибок: 0")

        self._log(f"Старт кампании на {len(selected_serials)} устройствах. Платформа: {self.var_platform.get().upper()}")

        # Запуск в фоновом потоке
        self._campaign_thread = threading.Thread(
            target=self._run_campaign_worker,
            args=(selected_serials,),
            daemon=True,
        )
        self._campaign_thread.start()

    def _on_stop_campaign(self) -> None:
        """Останавливает запущенную кампанию."""
        if not self._is_running:
            return
        self._stop_event.set()
        self._log("Запрос на экстренную остановку кампании...")
        self.lbl_main_status.config(text="● Остановка...", foreground=WARNING)

    def _run_campaign_worker(self, serials: list[str]) -> None:
        """Фоновый поток выполнения кампании через asyncio event loop."""
        loop = asyncio.new_event_loop()
        asyncio.set_event_loop(loop)

        platform = self.var_platform.get().strip().lower()
        url = self.var_url.get().strip()
        target_duration = float(self.var_duration.get())
        like_prob = float(self.var_like_prob.get()) / 100.0
        use_jitter = self.var_use_jitter.get()
        use_warmup = self.var_organic_warmup.get()
        user_id = int(self.var_user_id.get())
        adb_path = getattr(self.adb_client, "adb_path", "adb") or "adb"

        success_count = 0
        likes_count = 0
        captcha_count = 0

        async def run_one_device(serial: str) -> dict[str, Any]:
            nonlocal success_count, likes_count, captcha_count

            driver = LocalUsbDeviceDriver(serial=serial, adb_path=adb_path)

            min_jitter = 2.0 if use_jitter else 0.1
            max_jitter = 12.0 if use_jitter else 0.5
            swipes = 2 if use_warmup else 0

            worker = SocialCampaignWorker(
                driver=driver,
                url=url,
                platform=platform,
                target_duration=target_duration,
                user_id=user_id,
                like_probability=like_prob,
                min_jitter=min_jitter,
                max_jitter=max_jitter,
                organic_swipes=swipes,
            )

            # Обновление UI: Jitter
            self._update_tree(serial, status="⏳ Ожидание", action="Jitter-пауза...")
            self.after(0, lambda: self._log(f"[{serial[-6:]}] Ожидание естественной задержки..."))

            if self._stop_event.is_set():
                return {"status": "cancelled", "device_id": serial}

            # Модифицированный запуск с прогрессом
            try:
                # 1. Jitter
                jitter = random.uniform(min_jitter, max_jitter)
                for _ in range(int(jitter * 2)):
                    if self._stop_event.is_set():
                        return {"status": "cancelled", "device_id": serial}
                    await asyncio.sleep(0.5)

                # 2. Открытие ролика
                self._update_tree(serial, status="🔗 Запуск", action="Открытие видео...")
                self.after(0, lambda: self._log(f"[{serial[-6:]}] Открытие {url}..."))
                pkg = PLATFORM_PACKAGES.get(platform, "")
                await driver.open_url(url, package=pkg, user_id=user_id)
                await asyncio.sleep(3.5)

                if self._stop_event.is_set():
                    await driver.shell(f"am force-stop {pkg}")
                    return {"status": "cancelled", "device_id": serial}

                # 3. Проверка капчи
                if self.var_check_captcha.get() and await worker._check_captcha():
                    self._update_tree(serial, status="⚠️ Капча", action="Требуется проверка", result="Капча")
                    self.after(0, lambda: self._log(f"[{serial[-6:]}] Внимание: обнаружена капча или окно логина!"))
                    captcha_count += 1
                    return {"status": "captcha_detected", "device_id": serial}

                # 4. Просмотр ролика
                watch_factor = random.uniform(0.75, 1.30)
                actual_duration = target_duration * watch_factor
                self._update_tree(serial, status="👁 Просмотр", action=f"Просмотр ({int(actual_duration)}s)", time_str=f"{int(actual_duration)}s")
                self.after(0, lambda: self._log(f"[{serial[-6:]}] Просмотр ролика ({int(actual_duration)} сек)..."))

                start_t = time.monotonic()
                while time.monotonic() - start_t < actual_duration:
                    if self._stop_event.is_set():
                        await driver.shell(f"am force-stop {pkg}")
                        return {"status": "cancelled", "device_id": serial}
                    elapsed = int(time.monotonic() - start_t)
                    self._update_tree(serial, action=f"Просмотр ({elapsed}/{int(actual_duration)}s)")
                    await asyncio.sleep(1.0)

                # 5. Случайный лайк
                liked = False
                if random.random() < like_prob:
                    self._update_tree(serial, status="❤️ Лайк", action="Двойной тап...", like_str="Да")
                    self.after(0, lambda: self._log(f"[{serial[-6:]}] Поставлен лайк ❤️"))
                    await driver.tap(540, 1100)
                    await asyncio.sleep(0.15)
                    await driver.tap(540, 1100)
                    liked = True
                    likes_count += 1
                    await asyncio.sleep(1.0)

                # 6. Размытие рекомендациями
                if swipes > 0:
                    for i in range(swipes):
                        if self._stop_event.is_set():
                            break
                        self._update_tree(serial, status="📱 Размытие", action=f"Свайп ленты ({i+1}/{swipes})")
                        await driver.swipe(540, 1600, 540, 400, duration_ms=random.randint(220, 350))
                        await asyncio.sleep(random.uniform(4.0, 7.0))

                # 7. Закрытие
                await driver.shell(f"am force-stop {pkg}")

                success_count += 1
                self._update_tree(serial, status="✅ Готово", action="Завершено успешно", result="Успех", like_str="Да" if liked else "Нет")
                self.after(0, lambda: self._log(f"[{serial[-6:]}] Сценарий завершен успешно!"))
                return {"status": "success", "device_id": serial}

            except Exception as exc:
                self._update_tree(serial, status="❌ Ошибка", action=str(exc)[:30], result="Сбой")
                self.after(0, lambda: self._log(f"[{serial[-6:]}] Ошибка: {exc}"))
                return {"status": "error", "device_id": serial, "error": str(exc)}

        async def run_all():
            tasks = [run_one_device(s) for s in serials]
            await asyncio.gather(*tasks, return_exceptions=True)

        try:
            loop.run_until_complete(run_all())
        finally:
            loop.close()
            self.after(0, lambda: self._on_campaign_finished(success_count, likes_count, captcha_count))

    def _update_tree(
        self,
        serial: str,
        status: str | None = None,
        action: str | None = None,
        time_str: str | None = None,
        like_str: str | None = None,
        result: str | None = None,
    ) -> None:
        def _apply():
            try:
                if not self.tree.exists(serial):
                    return
                current = list(self.tree.item(serial, "values"))
                # (serial, status, action, time, like, result)
                if status is not None:
                    current[1] = status
                if action is not None:
                    current[2] = action
                if time_str is not None:
                    current[3] = time_str
                if like_str is not None:
                    current[4] = like_str
                if result is not None:
                    current[5] = result
                self.tree.item(serial, values=tuple(current))
            except Exception:
                pass
        self.after(0, _apply)

    def _on_campaign_finished(self, success: int, likes: int, captchas: int) -> None:
        self._is_running = False
        self.btn_start.config(state=tk.NORMAL, bg="#10b981")
        self.btn_stop.config(state=tk.DISABLED, bg="#374151", fg="#9ca3af")

        self.lbl_stat_success.config(text=f"Успешно: {success}")
        self.lbl_stat_likes.config(text=f"Лайков: {likes}")
        self.lbl_stat_captcha.config(text=f"Капч/Ошибок: {captchas}")
        self.progressbar.config(value=self.progressbar["maximum"])

        status_text = "● Кампания завершена" if not self._stop_event.is_set() else "● Кампания остановлена пользователем"
        color = "#22c55e" if not self._stop_event.is_set() else WARNING
        self.lbl_main_status.config(text=status_text, foreground=color)
        self._log(f"=== Кампания завершена. Успешно: {success}, Лайков: {likes}, Капч/Ошибок: {captchas} ===")
