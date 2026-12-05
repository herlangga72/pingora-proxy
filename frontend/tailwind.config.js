/** @type {import('tailwindcss').Config} */
export default {
  content: ['./src/**/*.{html,js,svelte,ts}'],
  theme: {
    extend: {
      colors: {
        sd: {
          primary: '#2F318B',
          primaryDark: '#24266B',
          secondary: '#FFB800',
          tertiary: '#1CBDB3',
          background: '#F6F8F9',
          surface: '#FFFFFF',
          line: '#E4E9F0',
          text: '#2C2C2E',
          muted: '#6E7C87',
          chip: '#EBEBFF',
          soft: '#F1F8FF'
        }
      },
      fontFamily: {
        sans: ['"Open Sans"', 'ui-sans-serif', 'system-ui', 'sans-serif'],
        display: ['"Plus Jakarta Sans"', '"Open Sans"', 'ui-sans-serif', 'sans-serif']
      }
    },
  },
  plugins: [],
}
