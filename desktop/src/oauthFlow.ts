import type { OAuthFlowStatusView } from "@animus/client";

export interface QrFlowView {
  qrUrl: string | null;
  stage: string | null;
  message: string | null;
  status: OAuthFlowStatusView["status"] | null;
  error: string | null;
}

export function qrFlowView(flow: OAuthFlowStatusView | null): QrFlowView {
  if (!flow) {
    return { qrUrl: null, stage: null, message: null, status: null, error: null };
  }
  return {
    qrUrl: flow.qr_url ?? null,
    stage: flow.stage ?? null,
    message: flow.message ?? null,
    status: flow.status,
    error: flow.error ?? null,
  };
}
