import AppKit
import Foundation
import SwiftUI

// MARK: - Модель устройства

enum DeviceStatus: String, Codable, CaseIterable, Sendable {
    case ready
    case offline
    case unauthorized
    case conflict
    case unsupported

    var title: String {
        switch self {
        case .ready: return "Готов"
        case .offline: return "Не в сети"
        case .unauthorized: return "Нет доступа"
        case .conflict: return "Конфликт"
        case .unsupported: return "Не поддерживается"
        }
    }

    var color: Color {
        switch self {
        case .ready: return .green
        case .offline: return .gray
        case .unauthorized: return .orange
        case .conflict: return .red
        case .unsupported: return .purple
        }
    }
}

struct Device: Codable, Equatable, Sendable {
    let serial: String
    let model: String
    let state: String
    let transport: String?
    let usb: String?
    let status: DeviceStatus
}

// MARK: - Ошибки ядра

enum CoreError: LocalizedError, Sendable {
    case executableNotFound(String)
    case launchFailed(String)
    case nonZeroExit(Int32)
    case invalidOutput(String)

    var errorDescription: String? {
        switch self {
        case .executableNotFound(let path):
            return "Не найден исполняемый файл ядра: \(path). Укажите путь в DROIDHUB_CORE."
        case .launchFailed(let reason):
            return "Не удалось запустить ядро DroidHub: \(reason)"
        case .nonZeroExit(let code):
            return "Ядро DroidHub завершилось с кодом \(code)."
        case .invalidOutput(let reason):
            return "Некорректный ответ ядра DroidHub: \(reason)"
        }
    }
}

// MARK: - Запуск ядра

enum CoreRunner {
    static func loadDevices(demo: Bool) -> Result<[Device], CoreError> {
        do {
            let executable = try resolveExecutable()

            let process = Process()
            process.executableURL = executable
            process.arguments = demo ? ["--demo"] : []

            let stdoutPipe = Pipe()
            process.standardOutput = stdoutPipe
            // stderr намеренно не перенаправляем: он наследуется от приложения.

            do {
                try process.run()
            } catch {
                throw CoreError.launchFailed(error.localizedDescription)
            }

            // Сначала вычитываем stdout до EOF, затем ждём завершения.
            let output = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()

            guard process.terminationStatus == 0 else {
                throw CoreError.nonZeroExit(process.terminationStatus)
            }

            do {
                return .success(try JSONDecoder().decode([Device].self, from: output))
            } catch {
                throw CoreError.invalidOutput(error.localizedDescription)
            }
        } catch let error as CoreError {
            return .failure(error)
        } catch {
            return .failure(.launchFailed(error.localizedDescription))
        }
    }

    private static func resolveExecutable() throws -> URL {
        let configured = ProcessInfo.processInfo.environment["DROIDHUB_CORE"]?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""

        let url: URL
        if !configured.isEmpty {
            url = URL(fileURLWithPath: (configured as NSString).expandingTildeInPath).standardizedFileURL
        } else if let executable = Bundle.main.executableURL {
            url = executable.deletingLastPathComponent().appendingPathComponent("droidhub-core")
        } else {
            throw CoreError.executableNotFound("droidhub-core рядом с приложением")
        }

        guard FileManager.default.isExecutableFile(atPath: url.path) else {
            throw CoreError.executableNotFound(url.path)
        }
        return url
    }
}

// MARK: - Вспомогательные модели

struct StatusCount: Identifiable {
    let status: DeviceStatus
    let count: Int

    var id: DeviceStatus { status }
}

struct IndexedDevice: Identifiable {
    let offset: Int
    let device: Device

    var id: Int { offset }
}

// MARK: - Состояние приложения

final class DeviceStore: ObservableObject {
    @Published private(set) var devices: [Device] = []
    @Published private(set) var errorMessage: String?
    @Published private(set) var isRefreshing = false
    @Published private(set) var lastUpdated: Date?

    let isDemo: Bool

    private var didLoad = false
    private let workQueue = DispatchQueue(label: "org.droidhub.desktop.core", qos: .userInitiated)

    init(arguments: [String] = CommandLine.arguments) {
        isDemo = arguments.contains("--demo")
    }

    var statusCounts: [StatusCount] {
        DeviceStatus.allCases.compactMap { status in
            let count = devices.reduce(into: 0) { partial, device in
                if device.status == status { partial += 1 }
            }
            return count > 0 ? StatusCount(status: status, count: count) : nil
        }
    }

    func refreshIfNeeded() {
        guard !didLoad else { return }
        didLoad = true
        refresh()
    }

    func refresh() {
        guard !isRefreshing else { return }
        isRefreshing = true

        let demo = isDemo
        workQueue.async { [weak self] in
            let result = CoreRunner.loadDevices(demo: demo)
            DispatchQueue.main.async {
                self?.apply(result)
            }
        }
    }

    private func apply(_ result: Result<[Device], CoreError>) {
        switch result {
        case .success(let items):
            devices = items
            errorMessage = nil
            lastUpdated = Date()
        case .failure(let error):
            devices = []
            errorMessage = error.errorDescription ?? "Не удалось получить список устройств."
        }
        isRefreshing = false
    }
}

// MARK: - Приложение

@main
struct DroidHubApp: App {
    @StateObject private var store = DeviceStore()

    var body: some Scene {
        WindowGroup("DroidHub · Парк") {
            ContentView(store: store)
                .frame(minWidth: 760, minHeight: 520)
                .onAppear { store.refreshIfNeeded() }
        }
        .windowResizability(.contentMinSize)
        .commands {
            CommandGroup(replacing: .newItem) {}
        }
    }
}

// MARK: - Экран

struct ContentView: View {
    @ObservedObject var store: DeviceStore
    @State private var searchText = ""

    private let version = "1.0.60 · прототип"

    private var filteredDevices: [Device] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !query.isEmpty else { return store.devices }
        return store.devices.filter { device in
            [
                device.serial,
                device.model,
                device.state,
                device.transport ?? "",
                device.usb ?? "",
                device.status.title
            ].contains { $0.lowercased().contains(query) }
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            toolbar
            Divider()
            content
            Divider()
            footer
        }
        .background(Color(nsColor: .windowBackgroundColor))
    }

    // MARK: Шапка

    private var header: some View {
        HStack(alignment: .center, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Text("DroidHub · Парк")
                        .font(.title2.weight(.semibold))
                    if store.isDemo {
                        Text("Демо-режим")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2)
                            .background(Capsule().fill(Color.orange.opacity(0.18)))
                            .foregroundStyle(.orange)
                            .help("Показаны синтетические устройства из демо-набора ядра")
                    }
                }
                Text(summary)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }

            Spacer(minLength: 12)

            HStack(spacing: 8) {
                ForEach(store.statusCounts) { item in
                    statusChip(status: item.status, count: item.count)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 14)
        .padding(.bottom, 10)
    }

    private var summary: String {
        if let error = store.errorMessage {
            return "Ошибка: \(error)"
        }
        if store.devices.isEmpty {
            return store.isRefreshing ? "Опрос устройств…" : "Устройства не обнаружены"
        }
        return "Устройств: \(store.devices.count)"
    }

    private func statusChip(status: DeviceStatus, count: Int) -> some View {
        HStack(spacing: 5) {
            Circle()
                .fill(status.color)
                .frame(width: 7, height: 7)
            Text("\(status.title) \(count)")
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(Capsule().fill(Color(nsColor: .controlBackgroundColor)))
        .overlay(Capsule().stroke(Color(nsColor: .separatorColor), lineWidth: 0.5))
    }

    // MARK: Панель поиска и обновления

    private var toolbar: some View {
        HStack(spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Поиск: модель, серийный номер, состояние…", text: $searchText)
                    .textFieldStyle(.plain)
                if !searchText.isEmpty {
                    Button {
                        searchText = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .help("Сбросить поиск")
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(RoundedRectangle(cornerRadius: 8).fill(Color(nsColor: .textBackgroundColor)))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color(nsColor: .separatorColor), lineWidth: 0.5))

            Button {
                store.refresh()
            } label: {
                HStack(spacing: 6) {
                    if store.isRefreshing {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: "arrow.clockwise")
                    }
                    Text(store.isRefreshing ? "Обновление…" : "Обновить")
                }
                .frame(minWidth: 96)
            }
            .buttonStyle(.borderedProminent)
            .disabled(store.isRefreshing)
            .keyboardShortcut("r", modifiers: .command)
            .help("Обновить список устройств (⌘R)")
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 10)
    }

    // MARK: Содержимое

    @ViewBuilder
    private var content: some View {
        if let error = store.errorMessage {
            errorView(error)
        } else if store.devices.isEmpty && store.isRefreshing {
            loadingView
        } else if store.devices.isEmpty {
            emptyView
        } else if filteredDevices.isEmpty {
            noResultsView
        } else {
            deviceList
        }
    }

    private var deviceList: some View {
        List {
            ForEach(indexedDevices) { item in
                DeviceRow(device: item.device)
            }
        }
        .listStyle(.inset)
    }

    private var indexedDevices: [IndexedDevice] {
        filteredDevices.enumerated().map { IndexedDevice(offset: $0.offset, device: $0.element) }
    }

    private var loadingView: some View {
        VStack(spacing: 10) {
            ProgressView()
                .controlSize(.large)
            Text("Опрашиваем устройства…")
                .font(.callout)
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var emptyView: some View {
        VStack(spacing: 10) {
            Image(systemName: "tray")
                .font(.system(size: 34))
                .foregroundStyle(.tertiary)
            Text("Устройства не найдены")
                .font(.headline)
            Text("Подключите Android-устройство по USB и нажмите «Обновить».")
                .font(.callout)
                .foregroundStyle(.secondary)
            Button("Обновить") {
                store.refresh()
            }
            .disabled(store.isRefreshing)
            .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var noResultsView: some View {
        VStack(spacing: 10) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 30))
                .foregroundStyle(.tertiary)
            Text("Ничего не найдено")
                .font(.headline)
            Text("По запросу «\(searchText)» нет совпадений.")
                .font(.callout)
                .foregroundStyle(.secondary)
            Button("Сбросить поиск") {
                searchText = ""
            }
            .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func errorView(_ message: String) -> some View {
        VStack(spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 30))
                .foregroundStyle(.orange)
            Text("Не удалось обновить парк")
                .font(.headline)
            Text(message)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 460)
            Button("Повторить") {
                store.refresh()
            }
            .disabled(store.isRefreshing)
            .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: Подвал

    private var footer: some View {
        HStack(spacing: 6) {
            if let updated = store.lastUpdated {
                Text("Обновлено: \(updated, format: .dateTime.hour().minute().second())")
            } else {
                Text(store.isRefreshing ? "Обновление…" : "Ещё не обновлялось")
            }
            if store.isDemo {
                Text("· демо-данные")
            }
            Spacer()
            Text(version)
        }
        .font(.caption2)
        .foregroundStyle(.tertiary)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }
}

// MARK: - Строка устройства

struct DeviceRow: View {
    let device: Device

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            RoundedRectangle(cornerRadius: 2)
                .fill(device.status.color)
                .frame(width: 4)
                .padding(.vertical, 2)

            VStack(alignment: .leading, spacing: 4) {
                Text(device.model.isEmpty ? "Без названия" : device.model)
                    .font(.headline)

                HStack(spacing: 10) {
                    Label(device.serial, systemImage: "number")
                    if let usb = device.usb, !usb.isEmpty {
                        Label(usb, systemImage: "cable.connector")
                    }
                }
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)

                HStack(spacing: 6) {
                    Text(device.state)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let transport = device.transport, !transport.isEmpty {
                        Text(transport)
                            .font(.caption2.weight(.medium))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Capsule().fill(Color(nsColor: .controlBackgroundColor)))
                            .overlay(Capsule().stroke(Color(nsColor: .separatorColor), lineWidth: 0.5))
                    }
                }
            }

            Spacer(minLength: 8)

            Text(device.status.title)
                .font(.caption.weight(.semibold))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Capsule().fill(device.status.color.opacity(0.15)))
                .foregroundStyle(device.status.color)
        }
        .padding(.vertical, 6)
        .textSelection(.enabled)
    }
}
