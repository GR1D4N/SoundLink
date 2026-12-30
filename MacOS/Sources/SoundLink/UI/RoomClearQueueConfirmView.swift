import SwiftUI

/// Confirmation sheet for "Очистить очередь" in a collaborative room. Styled
/// like every other window (header plate, divider, footer capsules); the
/// destructive accent keeps it unmistakable.
struct RoomClearQueueConfirmView: View {
    @Environment(\.dismiss) private var dismiss

    let count: Int
    let onConfirm: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            VStack(alignment: .leading, spacing: 8) {
                Text("С сервера будут удалены все треки комнаты (\(count)).")
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.text)
                Text("Участники сразу увидят пустую очередь. Действие нельзя отменить.")
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.textSecondary)
            }
            .padding(26)
            .frame(maxWidth: .infinity, alignment: .leading)
            Divider().overlay(Color.white.opacity(0.08))
            footer
        }
        .frame(width: 440)
        .background(Color.black)
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "trash")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.danger)
                .frame(width: 40, height: 40)
                .glassCircle(tint: Theme.danger.opacity(0.28))
            VStack(alignment: .leading, spacing: 2) {
                Text("Очистить очередь")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
                Text("Комната останется на сервере")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textSecondary)
            }
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(height: 72)
    }

    private var footer: some View {
        HStack {
            Button { dismiss() } label: {
                GlassSecondaryButtonLabel(title: "Отмена")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.cancelAction)
            Spacer()
            Button {
                onConfirm()
                dismiss()
            } label: {
                Text("Очистить")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 18)
                    .frame(height: 36)
                    .glassCapsule(tint: Theme.danger.opacity(0.55), interactive: true)
                    .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.defaultAction)
        }
        .padding(.horizontal, 24)
        .frame(height: 68)
    }
}
