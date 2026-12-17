use eframe::egui;
use serde_json::Value;

pub(super) const MAIN: [(&str,&str);3] = [
("full_diagnostics","USB, Android, экран, батарея, память, хранилище, сеть и проба управления."),
("package_check","Проверяет по имени пакета, установлено ли нужное приложение в основном профиле Android."),
("phone_geo_setup","Автоматически настраивает часовой пояс, локаль и формат времени телефона под выбранное гео."),
];

pub(super) fn show(ui: &mut egui::Ui, scenarios: &[Value]) -> Option<usize> {
    ui.heading("Каталог сценариев");
    ui.add_space(6.);
    let columns = if ui.available_width() >= 640. { 2 } else { 1 };
    let mut opened = None;
    let mut focus = None;
    let mut ids = Vec::new();
    for row in MAIN.chunks(columns) {
        ui.columns(columns, |cols| {
            for (col, (key, description)) in cols.iter_mut().zip(row) {
                let index = scenarios
                    .iter()
                    .position(|s| s["id"] == *key)
                    .expect("catalog entry");
                let title = scenarios[index]["title"].as_str().unwrap();
                let card = egui::Frame::group(col.style())
                    .inner_margin(14)
                    .fill(col.visuals().window_fill())
                    .show(col, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new(title).strong().size(16.));
                        ui.allocate_ui(egui::vec2(ui.available_width(), 59.), |ui| {
                            ui.label(*description);
                        });
                        ui.button("Открыть")
                    });
                let button = card.inner;
                if button.has_focus() {
                    focus = Some(ids.len());
                }
                ids.push(button.id);
                if button.clicked() || card.response.interact(egui::Sense::click()).clicked() {
                    opened = Some(index);
                }
            }
        });
    }
    if let Some(i) = focus {
        use egui::Key::*;
        let next = ui.input_mut(|input| {
            [ArrowDown, ArrowRight, ArrowUp, ArrowLeft, Home, End]
                .into_iter()
                .find(|key| input.consume_key(egui::Modifiers::NONE, *key))
                .map(|key| match key {
                    Home => 0,
                    End => ids.len() - 1,
                    ArrowUp | ArrowLeft => (i + ids.len() - 1) % ids.len(),
                    _ => (i + 1) % ids.len(),
                })
        });
        if let Some(n) = next {
            ui.memory_mut(|m| m.request_focus(ids[n]));
        }
    }
    ui.add_space(6.);
    ui.collapsing("Дополнительные проверки", |ui| {
        for (i, s) in scenarios
            .iter()
            .enumerate()
            .filter(|(_, s)| !MAIN.iter().any(|(key, _)| s["id"] == *key))
        {
            if ui.button(s["title"].as_str().unwrap()).clicked() {
                opened = Some(i);
            }
        }
    });
    opened
}
