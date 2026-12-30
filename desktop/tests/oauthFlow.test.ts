import assert from "node:assert/strict";
import test from "node:test";
import { qrFlowView } from "../src/oauthFlow.ts";

test("qrFlowView maps pending, qr refresh, completion and failure", () => {
  assert.deepEqual(qrFlowView(null), {
    qrUrl: null,
    stage: null,
    message: null,
    status: null,
    error: null,
  });
  assert.deepEqual(
    qrFlowView({
      flow_id: "f",
      owner: { kind: "plugin", id: "qq" },
      status: "pending",
      qr_url: "https://qr",
      stage: "waiting_scan",
    }),
    {
      qrUrl: "https://qr",
      stage: "waiting_scan",
      message: null,
      status: "pending",
      error: null,
    },
  );
  assert.equal(
    qrFlowView({
      flow_id: "f",
      owner: { kind: "plugin", id: "qq" },
      status: "failed",
      error: "sign rejected",
    }).error,
    "sign rejected",
  );
  assert.equal(
    qrFlowView({ flow_id: "f", owner: { kind: "plugin", id: "qq" }, status: "completed" }).status,
    "completed",
  );
});
