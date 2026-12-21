import SwiftUI

/// Graphite Instrument design tokens (D1). Dark-only for v1.
enum Graphite {
    static let background = Color(red: 0.086, green: 0.090, blue: 0.094)
    static let surface = Color(red: 0.129, green: 0.133, blue: 0.141)
    static let primaryText = Color(white: 0.92)
    static let secondaryText = Color(white: 0.62)
    static let accent = Color(red: 0.45, green: 0.66, blue: 0.95)
    static let warning = Color(red: 0.85, green: 0.65, blue: 0.30)

    /// Secondary text that stays readable under Increase Contrast.
    static func secondary(increasedContrast: Bool) -> Color {
        increasedContrast ? primaryText : secondaryText
    }
}
