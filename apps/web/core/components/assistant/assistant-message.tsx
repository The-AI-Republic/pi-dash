/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import type { IAssistantLink, IAssistantMessage, IAssistantSkippedServer } from "@pi-dash/types";
import { ChatMessage, ChatToolActivity } from "@/components/chat/message";
import { ReplyCutOffNotice } from "@/components/assistant/reply-cut-off-notice";
import { ToolServersSkippedNotice } from "@/components/assistant/tool-servers-skipped-notice";

export function AssistantMessage({ message }: { message: IAssistantMessage }) {
  // Client-synthesized notice (tool_servers_skipped) — render inline, not as a
  // chat bubble.
  if (message.role === "notice") {
    const servers = (message.payload?.servers ?? []) as IAssistantSkippedServer[];
    return <ToolServersSkippedNotice servers={servers} />;
  }
  const isTool = message.role === "tool_call" || message.role === "tool_result";
  const links = (message.payload?.links ?? []) as IAssistantLink[];
  const bubble = (
    <ChatMessage
      role={message.role}
      content={message.content}
      status={message.status}
      toolActivity={isTool ? <ChatToolActivity content={message.content} links={links} /> : undefined}
    />
  );
  if (message.role === "assistant" && message.payload?.truncated === true) {
    return (
      <>
        {bubble}
        <ReplyCutOffNotice />
      </>
    );
  }
  return bubble;
}
