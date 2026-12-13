import { contextBridge, ipcRenderer, webUtils } from "electron";

contextBridge.exposeInMainWorld("animusDesktop", {
  apiUrl: process.env.ANIMUS_URL || "http://127.0.0.1:8787",
  platform: process.platform,
  listUserUiPlugins: () => ipcRenderer.invoke("animus:list-ui-plugins"),
  importUiPlugin: () => ipcRenderer.invoke("animus:import-ui-plugin"),
  removeUserUiPlugin: (id: string) => ipcRenderer.invoke("animus:remove-ui-plugin", id),
  pickFiles: () => ipcRenderer.invoke("animus:pick-files"),
  capture: (type: string) => ipcRenderer.invoke("animus:capture", type),
  attachCapture: (ticket: string) => ipcRenderer.invoke("animus:capture-attach", ticket),
  forgetCapture: () => ipcRenderer.invoke("animus:capture-forget"),
  pickFolder: () => ipcRenderer.invoke("animus:pick-folder"),
  openExternal: (url: string) => ipcRenderer.invoke("animus:open-external", url),
  getPathForFile: (file: File) => webUtils.getPathForFile(file),
  apiRequest: (req: {
    path: string;
    method?: string;
    headers?: Record<string, string>;
    body?: string;
  }) => ipcRenderer.invoke("animus:api-request", req),
  apiStreamOpen: (req: {
    streamId: string;
    path: string;
    method?: string;
    headers?: Record<string, string>;
    body?: string;
  }) => ipcRenderer.invoke("animus:api-stream-open", req),
  apiStreamAbort: (streamId: string) => ipcRenderer.send("animus:api-stream-abort", streamId),
  onApiStreamEvent: (
    handler: (evt: {
      type: "chunk" | "end" | "error";
      streamId: string;
      chunk?: Uint8Array;
      message?: string;
    }) => void,
  ) => {
    const listener = (
      _ipcEvt: unknown,
      payload: {
        type: "chunk" | "end" | "error";
        streamId: string;
        chunk?: Uint8Array;
        message?: string;
      },
    ) => handler(payload);
    ipcRenderer.on("animus:api-stream-event", listener);
    return () => {
      ipcRenderer.removeListener("animus:api-stream-event", listener);
    };
  },
});
