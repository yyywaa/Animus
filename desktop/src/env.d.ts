export interface DiskUiPluginPack {
  id: string;
  name: string;
  description?: string;
  author?: string;
  version?: string;
  styleCss?: string;
  widgetCode?: string;
}

export interface IpcApiResponse {
  status: number;
  statusText: string;
  headers: Record<string, string>;
  bodyText: string;
}

export interface IpcApiStreamEvent {
  type: "chunk" | "end" | "error";
  streamId: string;
  chunk?: Uint8Array;
  message?: string;
}

export type DesktopTool = "device.activity" | "device.foreground" | "device.screenshot" | "device.clipboard";
export interface SharingState {
  connected: boolean;
  paused: boolean;
  grants: { actor:string; label:string; tool:DesktopTool; source?:{name:string} }[];
  log: {actor:string; tool:DesktopTool; time:number; status:"denied"|"shared"|"unavailable"}[];
}

declare global {
  interface Window {
    animusDesktop?: {
      startupIssue?: () => Promise<"missing" | "launch" | "exited" | "timeout" | null>;
      apiUrl: string;
      platform: string;
      listUserUiPlugins: () => Promise<DiskUiPluginPack[]>;
      importUiPlugin: () => Promise<{
        cancelled: boolean;
        importedId?: string;
        plugins: DiskUiPluginPack[];
      }>;
      removeUserUiPlugin: (id: string) => Promise<DiskUiPluginPack[]>;
      pickFiles: () => Promise<string[]>;
      sharing: (action: "state" | "grant" | "revoke" | "stop" | "pause" | "resume", actor?: string, tool?: DesktopTool) => Promise<SharingState>;
      onSharingChanged: (handler: (value: SharingState) => void) => () => void;
      pickFolder?: () => Promise<string | null>;
      openExternal?: (url: string) => Promise<void>;
      copyText?: (text: string) => Promise<boolean>;
      getPathForFile: (file: File) => string;
      apiRequest?: (req: {
        path: string;
        method?: string;
        headers?: Record<string, string>;
        body?: string;
      }) => Promise<IpcApiResponse>;
      apiStreamOpen?: (req: {
        streamId: string;
        path: string;
        method?: string;
        headers?: Record<string, string>;
        body?: string;
      }) => Promise<{ status: number; statusText: string; headers: Record<string, string> }>;
      apiStreamAbort?: (streamId: string) => void;
      onApiStreamEvent?: (handler: (evt: IpcApiStreamEvent) => void) => () => void;
    };
  }
}
