import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';

import '@fontsource/jost/400.css';
import '@fontsource/jost/500.css';
import '@fontsource/jost/600.css';
import '@fontsource/jost/700.css';
import '@fontsource/barlow-condensed/400.css';
import '@fontsource/barlow-condensed/500.css';
import '@fontsource/barlow-condensed/600.css';
import '@fontsource/barlow-condensed/700.css';
import '@fontsource/plus-jakarta-sans/400.css';
import '@fontsource/plus-jakarta-sans/500.css';
import '@fontsource/plus-jakarta-sans/600.css';
import '@fontsource/plus-jakarta-sans/700.css';
import '@fontsource/jetbrains-mono/400.css';
import '@fontsource/jetbrains-mono/500.css';
import '@fontsource/jetbrains-mono/600.css';

import './index.css';
import App from './App';
import { loadLocalDeadlockFonts } from './lib/deadlockFonts';

const rootEl = document.getElementById('root');
if (!rootEl) {
  throw new Error('Glamour root container #root is missing');
}

// Give Valve's local fonts a brief head start so the wordmark never swaps typefaces on screen.
const FONT_GRACE_MS = 140;

void Promise.race([
  loadLocalDeadlockFonts(),
  new Promise<void>((resolve) => setTimeout(resolve, FONT_GRACE_MS)),
])
  .catch(() => undefined)
  .then(() => {
    createRoot(rootEl).render(
      <StrictMode>
        <App />
      </StrictMode>,
    );
  });
