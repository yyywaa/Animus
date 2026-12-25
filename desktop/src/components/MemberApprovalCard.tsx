import React, { useEffect, useState } from "react";
import type { AnimusClient } from "@animus/client";
import type { PhoneApprovalCardData } from "./ChatPane";

interface MemberApprovalCardProps {
  client: AnimusClient;
  approval: PhoneApprovalCardData;
  characterName?: string;
}

function shortParticipant(participant: string): string {
  return participant.replace(/^(character|user):/, "");
}

export const MemberApprovalCard: React.FC<MemberApprovalCardProps> = ({
  client,
  approval,
  characterName,
}) => {
  const [status, setStatus] = useState(approval.status);
  const [resolvedChannelId, setResolvedChannelId] = useState(
    approval.resolvedChannelId,
  );
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setStatus(approval.status);
    setResolvedChannelId(approval.resolvedChannelId);
  }, [approval.status, approval.resolvedChannelId]);

  async function resolve(approved: boolean) {
    if (submitting || status !== "pending") return;
    setSubmitting(true);
    setError(null);
    try {
      const result = await client.resolvePhoneApproval(
        approval.requestId,
        approved,
      );
      setStatus(result.status);
      if (result.channel_id) setResolvedChannelId(result.channel_id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  }

  const title =
    approval.action === "create_group"
      ? `请求创建群聊「${approval.groupName}」`
      : `请求向群聊「${approval.groupName}」添加成员`;

  return (
    <div className="rounded-lg border-2 border-amber-500 bg-amber-50 p-3 text-amber-950 space-y-2">
      <div className="rounded border border-amber-500 bg-amber-100 px-2.5 py-2 text-[12px] leading-relaxed">
        <strong>隐私开放提示</strong>：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？
      </div>
      <div className="text-[13px] font-semibold">{title}</div>
      <div className="text-[12px] space-y-1">
        {characterName && (
          <div>
            发起角色：<span className="font-medium">{characterName}</span>
          </div>
        )}
        <div>
          目标群聊：<span className="font-medium">{approval.groupName}</span>
        </div>
        <div>
          拟添加成员：
          {approval.targetMembers.length > 0
            ? approval.targetMembers.map(shortParticipant).join("、")
            : "（无）"}
        </div>
        {approval.reason && <div>申请理由：{approval.reason}</div>}
      </div>
      {status === "pending" ? (
        <div className="flex gap-2 pt-1">
          <button
            type="button"
            disabled={submitting}
            onClick={() => void resolve(true)}
            className="px-3 py-1.5 rounded border border-amber-700 bg-amber-600 text-white text-xs font-medium disabled:opacity-50 cursor-pointer"
          >
            {submitting ? "提交中…" : "确认添加"}
          </button>
          <button
            type="button"
            disabled={submitting}
            onClick={() => void resolve(false)}
            className="px-3 py-1.5 rounded border border-amber-700 bg-amber-50 text-amber-950 text-xs font-medium disabled:opacity-50 cursor-pointer"
          >
            拒绝
          </button>
        </div>
      ) : (
        <div className="text-xs font-medium">
          {status === "approved"
            ? `已同意${resolvedChannelId ? `（群聊 ${resolvedChannelId}）` : ""}`
            : "已拒绝"}
        </div>
      )}
      {error && (
        <div className="text-[11px] text-red-700 break-words">{error}</div>
      )}
    </div>
  );
};
