/** @type {import('tailwindcss').Config} */
module.exports = {
  content: ["./src/**/*.{html,js}"],
  darkMode: "class",
  theme: {
    extend: {
      fontFamily: {
        sans: ['"Segoe UI"', '"PingFang SC"', '"Microsoft YaHei"', "-apple-system", "BlinkMacSystemFont", "sans-serif"],
        mono: ['"Cascadia Code"', '"Consolas"', "ui-monospace", "SFMono-Regular", "Menlo", "monospace"],
      },
      colors: {
        ink: "var(--color-ink)",
        muted: "var(--color-muted)",
        subtle: "var(--color-subtle)",
        surface: "var(--color-surface)",
        hairline: "var(--color-hairline)",
        azure: "var(--color-primary)",
        azuretext: "var(--color-azure-text)",
        skyclear: "#0EA5E9",
        skywash: "var(--color-skywash)",
        success: "var(--color-success)",
        successtext: "var(--color-success-text)",
        successwash: "var(--color-success-wash)",
      },
    },
  },
  plugins: [],
};
