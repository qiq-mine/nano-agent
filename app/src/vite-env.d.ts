/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_NANO_SERVICE_URL?: string;
  readonly VITE_NANO_SESSION_ID?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
