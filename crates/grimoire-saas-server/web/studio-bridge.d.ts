export interface StudioHostCapabilities {
  runtime: "web-saas";
  hasNativeFs: false;
  hasOpfsCache: true;
  authProvider: "local-dev-clerk-compatible";
}

export interface StudioSaasBridge {
  capabilities: StudioHostCapabilities;
  gateway: {
    getUser(): Promise<unknown>;
    getUsage(): Promise<unknown>;
  };
  store: {
    get(key: string): Promise<unknown>;
    set(key: string, value: unknown): Promise<void>;
    delete(key: string): Promise<void>;
  };
  auth: {
    me(): Promise<unknown>;
    switchPersona(userId: string): Promise<unknown>;
  };
  projects: {
    list(): Promise<unknown>;
    create(title: string): Promise<unknown>;
    open(projectId: string): Promise<unknown>;
    commit(projectId: string, payload: unknown): Promise<unknown>;
    revisions(projectId: string): Promise<unknown>;
    restore(projectId: string, generation: number): Promise<unknown>;
    exportAudio(projectId: string, format: "wav" | "qoa"): Promise<unknown>;
  };
  tools: {
    /** `mirror: false` skips repeating the call in the in-browser engine. */
    execute(
      method: string,
      params?: Record<string, unknown>,
      options?: { mirror?: boolean },
    ): Promise<unknown>;
  };
  plugins: {
    /** The server's plugin catalog; web instruments carry `url`, `registerUrl` and `presetManifestUrl`. */
    list(): Promise<Array<Record<string, unknown>>>;
  };
  blobs: {
    head(sha256: string): Promise<boolean>;
    upload(sha256: string, ext: string, kind: string, bytes: ArrayBuffer): Promise<unknown>;
    download(sha256: string): Promise<ArrayBuffer>;
    peaks(sha256: string): Promise<Array<{ min: number; max: number }>>;
  };
  opfs: {
    writeDraft(filename: string, payload: string): Promise<{ ok: boolean; bytes?: number }>;
    readDraft(filename: string): Promise<{ ok: boolean; payload?: string }>;
  };
}
