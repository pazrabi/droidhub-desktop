"""Компактный мастер «Подключить телефон» (UsbSetupView) для вкладки «Парк».

Реализован на базе Tkinter/ttk в теме DroidHub в соответствии со стратегией
docs/desktop-strategy.md. В каждом из 11 состояний показывает одно конкретное
следующее действие, отображает счётчики готовых и проблемных устройств,
блокирует кнопку «Готово» до появления подтверждённого USB-телефона и
поддерживает клавиатурную навигацию в компактном окне.
"""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import Any, Callable, Mapping

from desktop import theme

# Список всех 11 поддерживаемых статусов
VALID_STATUSES = frozenset({
    "adb_missing",
    "checking",
    "adb_error",
    "empty",
    "unauthorized",
    "offline",
    "ambiguous",
    "unverified",
    "unavailable",
    "ready",
    "ready_with_issues",
})


def _plural_phones(n: int) -> str:
    """Склонение слова 'телефон'."""
    rem100 = n % 100
    rem10 = n % 10
    if 11 <= rem100 <= 19:
        return f"{n} телефонов"
    if rem10 == 1:
        return f"{n} телефон"
    if 2 <= rem10 <= 4:
        return f"{n} телефона"
    return f"{n} телефонов"


class UsbSetupView(ttk.Frame):
    """Компактный мастер настройки и подключения USB-телефонов.

    Контракт:
        UsbSetupView(parent, *, on_refresh, on_paths, on_done)
        set_status(snapshot: Mapping[str, Any])
    """

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_refresh: Callable[[], None] | None = None,
        on_paths: Callable[[], None] | None = None,
        on_done: Callable[[], None] | None = None,
        on_export: Callable[[], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.on_refresh = on_refresh
        self.on_paths = on_paths
        self.on_done = on_done
        self.on_export = on_export

        # Текущий снимок состояния
        self._current_status: str = "checking"
        self._counts: dict[str, int] = {
            "ready_count": 0,
            "unauthorized_count": 0,
            "offline_count": 0,
            "ambiguous_count": 0,
            "unverified_count": 0,
            "other_count": 0,
        }
        self._custom_message: str | None = None

        self._create_widgets()
        self._bind_keys()
        self._render_state()

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self) -> None:
        # Корневая карточка мастера
        self._card = ttk.LabelFrame(
            self,
            text=" МАСТЕР ПОДКЛЮЧЕНИЯ USB ",
            padding="14 12 14 12",
        )
        self._card.pack(fill=tk.BOTH, expand=True, padx=8, pady=8)

        # Верхняя панель: заголовок и бейдж
        header_bar = ttk.Frame(self._card)
        header_bar.pack(fill=tk.X, pady=(0, 8))

        self._lbl_title = ttk.Label(
            header_bar,
            text="Подключение телефонов по USB",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        )
        self._lbl_title.pack(side=tk.LEFT)

        self._badge_status = ttk.Label(
            header_bar,
            text="ПРОВЕРКА",
            style="Badge.TLabel",
            font=theme.BADGE_FONT,
        )
        self._badge_status.pack(side=tk.RIGHT)

        # Плашка состояния (иконка + понятное описание ситуации)
        self._status_box = ttk.Frame(self._card, padding="10 8 10 8")
        self._status_box.pack(fill=tk.X, pady=(0, 8))

        self._lbl_headline = ttk.Label(
            self._status_box,
            text="",
            font=theme.BOLD_FONT,
            wraplength=480,
        )
        self._lbl_headline.pack(anchor=tk.W, pady=(0, 2))

        self._lbl_details = ttk.Label(
            self._status_box,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
            wraplength=480,
        )
        self._lbl_details.pack(anchor=tk.W)

        # Блок: ОДНО КОНКРЕТНОЕ СЛЕДУЮЩЕЕ ДЕЙСТВИЕ
        self._action_box = ttk.LabelFrame(
            self._card,
            text=" Следующее действие ",
            padding="10 8 10 10",
        )
        self._action_box.pack(fill=tk.X, pady=(0, 10))

        self._lbl_next_action = ttk.Label(
            self._action_box,
            text="",
            font=theme.BODY_FONT,
            style="Header.TLabel",
            wraplength=480,
            justify=tk.LEFT,
        )
        self._lbl_next_action.pack(anchor=tk.W)

        # Блок сводки устройств (при наличии данных)
        self._summary_box = ttk.Frame(self._card, padding="4 2 4 4")
        self._summary_box.pack(fill=tk.X, pady=(0, 10))

        self._lbl_summary = ttk.Label(
            self._summary_box,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
            wraplength=480,
        )
        self._lbl_summary.pack(anchor=tk.W)

        # Нижняя панель действий с кнопками
        self._button_bar = ttk.Frame(self._card)
        self._button_bar.pack(fill=tk.X, side=tk.BOTTOM, pady=(4, 0))

        self._btn_paths = ttk.Button(
            self._button_bar,
            text="Настройки ADB…",
            style="Quiet.TButton",
            command=self._handle_paths,
        )
        self._btn_paths.pack(side=tk.LEFT, padx=(0, 6))

        self._btn_refresh = ttk.Button(
            self._button_bar,
            text="⟳ Проверить снова",
            style="Quiet.TButton",
            command=self._handle_refresh,
        )
        self._btn_refresh.pack(side=tk.LEFT)
        if self.on_export:
            ttk.Button(
                self._button_bar, text="Диагностика…", style="Quiet.TButton", command=self.on_export,
            ).pack(side=tk.LEFT, padx=(6, 0))

        self._btn_done = ttk.Button(
            self._button_bar,
            text="Готово →",
            style="Primary.TButton",
            command=self._handle_done,
            state="disabled",
        )
        self._btn_done.pack(side=tk.RIGHT)

        # Подсказка по клавиатуре
        self._lbl_key_hint = ttk.Label(
            self._card,
            text="Enter — применить готовое подключение  |  Esc — закрыть",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._lbl_key_hint.pack(side=tk.BOTTOM, anchor=tk.W, pady=(0, 4))

        # Адаптивный перенос текста при изменении размеров окна
        self.bind("<Configure>", self._on_configure)

    def _bind_keys(self) -> None:
        """Привязывает клавиши клавиатуры для удобства оператора."""
        self.bind("<Return>", self._on_key_return)
        self.bind("<KP_Enter>", self._on_key_return)
        self.bind("<Escape>", self._on_key_escape)
        for button in self._button_bar.winfo_children():
            def invoke(_event: tk.Event, target=button):
                target.invoke()
                return "break"

            button.bind("<Return>", invoke)
            button.bind("<KP_Enter>", invoke)

    def _on_configure(self, event: tk.Event) -> None:
        """Подстраивает wraplength меток под ширину фрейма."""
        wrap_width = max(280, event.width - 50)
        self._lbl_headline.configure(wraplength=wrap_width)
        self._lbl_details.configure(wraplength=wrap_width)
        self._lbl_next_action.configure(wraplength=wrap_width)
        self._lbl_summary.configure(wraplength=wrap_width)

    def _on_key_return(self, _event: tk.Event | None = None) -> None:
        """Клавиша Enter завершает мастер, если готово хотя бы одно устройство."""
        if self.is_done_enabled():
            self._handle_done()
        else:
            self._handle_refresh()

    def _on_key_escape(self, _event: tk.Event | None = None) -> None:
        """Клавиша Esc вызывает завершение или скрытие мастера."""
        if self.is_done_enabled():
            self._handle_done()

    # -------------------------------------------------------------------------
    # Обработчики действий
    # -------------------------------------------------------------------------

    def _handle_refresh(self) -> None:
        if self.on_refresh:
            self.on_refresh()

    def _handle_paths(self) -> None:
        if self.on_paths:
            self.on_paths()

    def _handle_done(self) -> None:
        if self.is_done_enabled() and self.on_done:
            self.on_done()

    # -------------------------------------------------------------------------
    # Отрисовка состояний
    # -------------------------------------------------------------------------

    def _render_state(self) -> None:
        status = self._current_status
        ready_count = self._counts["ready_count"]
        unauth_count = self._counts["unauthorized_count"]
        offline_count = self._counts["offline_count"]
        ambiguous_count = self._counts["ambiguous_count"]
        unverified_count = self._counts["unverified_count"]
        other_count = self._counts["other_count"]

        # «Готово» доступно строго при наличии подтверждённого готового USB-телефона
        can_finish = ready_count > 0
        if can_finish:
            self._btn_done.configure(state="normal", style="Primary.TButton")
        else:
            self._btn_done.configure(state="disabled", style="Quiet.TButton")

        # Формируем заголовок, бейдж, детали и следующее действие
        if status == "adb_missing":
            self._badge_status.configure(text="ADB НЕ НАЙДЕН", style="Danger.TLabel")
            self._lbl_headline.configure(
                text="Утилита ADB не найдена в системе",
                style="Danger.TLabel",
            )
            self._lbl_details.configure(
                text="Без рабочего ADB невозможно обнаружить подключённые по USB телефоны.",
            )
            self._lbl_next_action.configure(
                text="Нажмите «Настройки ADB…» и укажите путь к исполняемому файлу platform-tools.",
            )
            self._summary_box.pack_forget()

        elif status == "checking":
            self._badge_status.configure(text="ОПРОС…", style="Badge.TLabel")
            self._lbl_headline.configure(
                text="Поиск и опрос подключений через ADB…",
                style="Header.TLabel",
            )
            self._lbl_details.configure(
                text="Пожалуйста, подождите. Проверяется список доступных USB-устройств.",
            )
            self._lbl_next_action.configure(
                text="Ожидайте завершения опроса USB-портов или нажмите «Проверить снова».",
            )
            self._summary_box.pack_forget()

        elif status == "adb_error":
            self._badge_status.configure(text="СБОЙ ADB", style="Danger.TLabel")
            self._lbl_headline.configure(
                text="Ошибка при обращении к ADB-серверу",
                style="Danger.TLabel",
            )
            err_msg = self._custom_message or "Не удалось получить список устройств от ADB."
            self._lbl_details.configure(text=err_msg)
            self._lbl_next_action.configure(
                text="Проверьте настройки ADB и нажмите «Проверить снова».",
            )
            self._summary_box.pack_forget()

        elif status == "empty":
            self._badge_status.configure(text="НЕТ ТЕЛЕФОНОВ", style="Warning.TLabel")
            self._lbl_headline.configure(
                text="ADB не обнаружил ни одного подключённого телефона",
                style="Warning.TLabel",
            )
            self._lbl_details.configure(
                text="Причина пустого списка пока неизвестна (кабель, питание, порт или режим отладки).",
            )
            self._lbl_next_action.configure(
                text="1. Используйте USB-кабель с передачей данных (не только зарядный).\n"
                     "2. Разблокируйте экран телефона.\n"
                     "3. Включите «Отладку по USB» в настройках «Для разработчиков» на телефоне.",
            )
            self._summary_box.pack_forget()

        elif status == "unauthorized":
            self._badge_status.configure(text="ЖДЁТ ДОВЕРИЯ", style="Warning.TLabel")
            self._lbl_headline.configure(
                text="Телефон подключён, но ожидает подтверждения RSA-ключа",
                style="Warning.TLabel",
            )
            self._lbl_details.configure(
                text=f"Найдено устройств, требующих подтверждения доверия: {unauth_count}.",
            )
            self._lbl_next_action.configure(
                text="Разблокируйте экран телефона и в появившемся запросе «Разрешить отладку по USB?» нажмите «Разрешить».",
            )
            self._summary_box.pack_forget()

        elif status == "offline":
            self._badge_status.configure(text="ОФЛАЙН", style="Warning.TLabel")
            self._lbl_headline.configure(
                text="Устройство подключено, но не отвечает (offline)",
                style="Warning.TLabel",
            )
            self._lbl_details.configure(
                text=f"В состоянии оффлайн находится: {_plural_phones(offline_count)}.",
            )
            self._lbl_next_action.configure(
                text="Переподключите USB-кабель телефона или перезагрузите его, затем нажмите «Проверить снова».",
            )
            self._summary_box.pack_forget()

        elif status == "ambiguous":
            self._badge_status.configure(text="КОНФЛИКТ ID", style="Warning.TLabel")
            self._lbl_headline.configure(
                text="Обнаружены повторяющиеся или некорректные идентификаторы",
                style="Warning.TLabel",
            )
            self._lbl_details.configure(
                text=f"Записей с конфликтующим serial: {ambiguous_count}.",
            )
            self._lbl_next_action.configure(
                text="Отключите дублирующее устройство или распределите телефоны по разным USB-портам.",
            )
            self._summary_box.pack_forget()

        elif status == "unverified":
            self._badge_status.configure(text="ВЕРИФИКАЦИЯ", style="Badge.TLabel")
            self._lbl_headline.configure(
                text="Проверка возможностей подключённых телефонов…",
                style="Header.TLabel",
            )
            self._lbl_details.configure(
                text=f"Ожидает подтверждения готовности: {_plural_phones(unverified_count)}.",
            )
            self._lbl_next_action.configure(
                text="Подключите телефон кабелем с передачей данных и нажмите «Проверить снова».",
            )
            self._summary_box.pack_forget()

        elif status == "unavailable":
            self._badge_status.configure(text="НЕДОСТУПЕН", style="Danger.TLabel")
            self._lbl_headline.configure(
                text="Телефон сейчас недоступен для проверки",
                style="Danger.TLabel",
            )
            self._lbl_details.configure(
                text="ADB обнаружил устройство в состоянии, которое не подходит для проверки.",
            )
            self._lbl_next_action.configure(
                text="Запустите Android в обычном режиме и нажмите «Проверить снова».",
            )
            self._summary_box.pack_forget()

        elif status == "ready":
            self._badge_status.configure(text="ГОТОВО", style="Success.TLabel")
            self._lbl_headline.configure(
                text=f"Подтверждено и готово: {_plural_phones(ready_count)}",
                style="Success.TLabel",
            )
            self._lbl_details.configure(
                text="Все подключённые телефоны авторизованы и готовы к работе в «Парке» и сценариях.",
            )
            self._lbl_next_action.configure(
                text="Нажмите кнопку «Готово →» (или Enter), чтобы перейти к работе со списком устройств.",
            )
            self._summary_box.pack_forget()

        elif status == "ready_with_issues":
            self._badge_status.configure(text="ЧАСТИЧНО", style="Warning.TLabel")
            self._lbl_headline.configure(
                text=f"Готово к работе: {_plural_phones(ready_count)} (есть неполадки)",
                style="Warning.TLabel",
            )
            self._lbl_details.configure(
                text="Часть телефонов готова, но другие устройства требуют вмешательства оператора.",
            )

            # Составляем детальный отчёт: что именно мешает остальным
            issues: list[str] = []
            if unauth_count > 0:
                issues.append(f"• Ожидают подтверждения доверия на экране: {_plural_phones(unauth_count)}")
            if offline_count > 0:
                issues.append(f"• Нет связи (офлайн): {_plural_phones(offline_count)}")
            if ambiguous_count > 0:
                issues.append(f"• Конфликтующих или дублирующихся: {_plural_phones(ambiguous_count)}")
            if unverified_count > 0:
                issues.append(f"• Ожидают верификации возможностей: {_plural_phones(unverified_count)}")
            if other_count > 0:
                issues.append(f"• Прочие неполадки: {_plural_phones(other_count)}")

            self._summary_box.pack(fill=tk.X, pady=(0, 10))
            self._lbl_summary.configure(text="\n".join(issues))

            self._lbl_next_action.configure(
                text=f"Нажмите «Готово →» для работы с {ready_count} готовыми телефонами, "
                     f"либо подтвердите доверие на остальных устройствах и обновите список.",
            )

        else:
            # Неизвестный статус: отображаем общее состояние
            self._badge_status.configure(text=status.upper(), style="Status.TLabel")
            self._lbl_headline.configure(text=f"Статус подключения: {status}", style="Header.TLabel")
            self._lbl_details.configure(text=self._custom_message or "")
            self._lbl_next_action.configure(text="Нажмите «Проверить снова» для обновления состояния.")
            self._summary_box.pack_forget()

    # -------------------------------------------------------------------------
    # Публичный контракт
    # -------------------------------------------------------------------------

    def set_status(self, snapshot: Mapping[str, Any]) -> None:
        """Принимает снимок состояния USB-подключения.

        Параметры snapshot:
            status: str (один из 11 статусов)
            ready_count: int
            unauthorized_count: int
            offline_count: int
            ambiguous_count: int
            unverified_count: int
            other_count: int
            message / error_message (опционально)
        """
        raw_status = str(snapshot.get("status", "checking")).lower()
        if raw_status in VALID_STATUSES:
            self._current_status = raw_status
        else:
            self._current_status = raw_status

        self._counts = {
            "ready_count": max(0, int(snapshot.get("ready_count", 0))),
            "unauthorized_count": max(0, int(snapshot.get("unauthorized_count", 0))),
            "offline_count": max(0, int(snapshot.get("offline_count", 0))),
            "ambiguous_count": max(0, int(snapshot.get("ambiguous_count", 0))),
            "unverified_count": max(0, int(snapshot.get("unverified_count", 0))),
            "other_count": max(0, int(snapshot.get("other_count", 0))),
        }

        self._custom_message = (
            snapshot.get("error_message") or snapshot.get("message")
        )

        self._render_state()

    def get_current_status(self) -> str:
        """Возвращает текущий статус подключения."""
        return self._current_status

    def get_counts(self) -> dict[str, int]:
        """Возвращает копию текущих счётчиков устройств."""
        return dict(self._counts)

    def is_done_enabled(self) -> bool:
        """True, если кнопка «Готово» доступна (есть хотя бы одно готовое устройство)."""
        return self._counts["ready_count"] > 0

    def get_next_action_text(self) -> str:
        """Возвращает текст текущего рекомендуемого действия."""
        return self._lbl_next_action.cget("text")

    def get_status_title(self) -> str:
        """Возвращает заголовок текущего статуса."""
        return self._lbl_headline.cget("text")

    def trigger_refresh(self) -> None:
        """Программно инициирует обновление (вызывает on_refresh)."""
        self._handle_refresh()

    def trigger_paths(self) -> None:
        """Программно инициирует настройку путей (вызывает on_paths)."""
        self._handle_paths()

    def trigger_done(self) -> bool:
        """Программно инициирует завершение мастера.

        Возвращает:
            True, если «Готово» было доступно и вызван on_done;
            False, если готовых устройств нет и вызов отклонён.
        """
        if self.is_done_enabled():
            self._handle_done()
            return True
        return False


# -----------------------------------------------------------------------------
# Демонстрационный стенд
# -----------------------------------------------------------------------------

def _run_demo() -> None:
    """Запускает демонстрационный стенд мастера подключения USB."""
    root = tk.Tk()
    root.title("DroidHub Desktop · Мастер USB (Демо)")
    root.geometry("520x420")
    theme.install(root)

    demo_states = [
        {"status": "adb_missing"},
        {"status": "checking"},
        {"status": "empty"},
        {"status": "unauthorized", "unauthorized_count": 1},
        {"status": "ready_with_issues", "ready_count": 1, "unauthorized_count": 1, "offline_count": 1},
        {"status": "ready", "ready_count": 2},
    ]
    idx = 0

    def on_refresh() -> None:
        nonlocal idx
        idx = (idx + 1) % len(demo_states)
        view.set_status(demo_states[idx])
        print(f"[Демо] Обновление -> {demo_states[idx]['status']}")

    def on_paths() -> None:
        print("[Демо] Открытие диалога путей к ADB")

    def on_done() -> None:
        print(f"[Демо] Готово! Подтверждено телефонов: {view.get_counts()['ready_count']}")
        root.destroy()

    view = UsbSetupView(
        root,
        on_refresh=on_refresh,
        on_paths=on_paths,
        on_done=on_done,
    )
    view.pack(fill=tk.BOTH, expand=True)
    view.set_status(demo_states[0])

    root.mainloop()


if __name__ == "__main__":
    _run_demo()
