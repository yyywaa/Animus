"""Pure-stdlib MCP stdio server for Animus Multi-Account Mail plugin."""
import json
import os
import sys

from drivers.webhook_only import WebhookOnlyDriver
from router import MailRouter
from webhook_parsers import parse_and_verify_webhook

PROTOCOL_VERSION = "2024-11-05"

TOOLS = [
    {
        "name": "list_accounts",
        "description": "List all configured email accounts (aliases, email addresses, provider profiles, and default flag).",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "list_folders",
        "description": "List mailbox folders/labels for the chosen or default email account.",
        "inputSchema": {
            "type": "object",
            "properties": {"account": {"type": "string", "description": "Optional account alias or email address."}},
        },
    },
    {
        "name": "list_messages",
        "description": "List recent emails in a folder.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "account": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
                "limit": {"type": "integer", "default": 20},
                "unread_only": {"type": "boolean", "default": False},
            },
        },
    },
    {
        "name": "get_message",
        "description": "Fetch full headers, body text, and attachment metadata of a specific email.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "search_messages",
        "description": "Search emails by keyword, sender, or subject.",
        "inputSchema": {
            "type": "object",
            "required": ["query"],
            "properties": {
                "account": {"type": "string"},
                "query": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
                "limit": {"type": "integer", "default": 20},
            },
        },
    },
    {
        "name": "create_draft",
        "description": "Save a new email draft without sending.",
        "inputSchema": {
            "type": "object",
            "required": ["to", "subject", "body"],
            "properties": {
                "account": {"type": "string"},
                "to": {"type": "string"},
                "subject": {"type": "string"},
                "body": {"type": "string"},
                "cc": {"type": "string"},
                "folder": {"type": "string", "default": "Drafts"},
            },
        },
    },
    {
        "name": "update_draft",
        "description": "Update an existing email draft.",
        "inputSchema": {
            "type": "object",
            "required": ["draft_id", "to", "subject", "body"],
            "properties": {
                "account": {"type": "string"},
                "draft_id": {"type": "string"},
                "to": {"type": "string"},
                "subject": {"type": "string"},
                "body": {"type": "string"},
                "cc": {"type": "string"},
                "folder": {"type": "string", "default": "Drafts"},
            },
        },
    },
    {
        "name": "send_email",
        "description": "Send an email from the chosen or default account.",
        "inputSchema": {
            "type": "object",
            "required": ["to", "subject", "body"],
            "properties": {
                "account": {"type": "string"},
                "to": {"type": "string"},
                "subject": {"type": "string"},
                "body": {"type": "string"},
                "cc": {"type": "string"},
                "bcc": {"type": "string"},
            },
        },
    },
    {
        "name": "reply_email",
        "description": "Reply to an existing email thread.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id", "body"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "body": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
                "reply_all": {"type": "boolean", "default": False},
            },
        },
    },
    {
        "name": "forward_email",
        "description": "Forward an existing email to another recipient.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id", "to"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "to": {"type": "string"},
                "note": {"type": "string", "default": ""},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "mark_read",
        "description": "Mark an email as read.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "mark_unread",
        "description": "Mark an email as unread.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "flag_message",
        "description": "Star/flag or unflag an email.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "flagged": {"type": "boolean", "default": True},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "move_message",
        "description": "Move an email to another folder or label.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id", "destination_folder"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "destination_folder": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "archive_message",
        "description": "Archive an email.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
                "archive_folder": {"type": "string", "default": "Archive"},
            },
        },
    },
    {
        "name": "delete_message",
        "description": "Move an email to trash / delete it.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "download_attachment",
        "description": "Download an email attachment strictly inside download_dir.",
        "inputSchema": {
            "type": "object",
            "required": ["message_id", "filename"],
            "properties": {
                "account": {"type": "string"},
                "message_id": {"type": "string"},
                "filename": {"type": "string"},
                "folder": {"type": "string", "default": "INBOX"},
            },
        },
    },
    {
        "name": "handle_webhook",
        "description": "Verify and normalize inbound mail webhooks (Cloudflare Email Routing, Resend, Mailgun, Postmark, RFC822 MIME) into Animus standard events.",
        "inputSchema": {"type": "object", "properties": {}},
    },
]


def dispatch_tool(router, name, args):
    args = args or {}
    if name == "list_accounts":
        return {"accounts": router.list_accounts()}

    if name == "handle_webhook":
        global_secret = (os.environ.get("ANIMUS_MAIL_WEBHOOK_SECRET") or "").strip()
        accounts = router.raw_accounts()
        result = parse_and_verify_webhook(args, accounts, global_secret=global_secret)
        full_msg = result.pop("_full_message", None)
        if result.get("accepted") and full_msg:
            src = full_msg.get("account")
            for acc in accounts:
                if (acc.get("account_id") or "") == src and (
                    (acc.get("profile_id") or "").lower() == "webhook_only"
                ):
                    WebhookOnlyDriver(acc, data_dir=router.data_dir).record_inbound(full_msg)
                    break
        return result

    account = args.get("account")
    acc, driver = router.get_driver(account)
    account_id = acc.get("account_id", "")

    if not hasattr(driver, name):
        raise ValueError(f"{name} is unavailable for {acc.get('profile_id')}. Connect using IMAP/SMTP for this operation.")

    if name == "list_folders":
        return {"account": account_id, "folders": driver.list_folders()}
    if name == "list_messages":
        return {
            "account": account_id,
            "messages": driver.list_messages(
                folder=args.get("folder", "INBOX"),
                limit=args.get("limit", 20),
                unread_only=bool(args.get("unread_only", False)),
            ),
        }
    if name == "get_message":
        return {
            "account": account_id,
            "message": driver.get_message(
                message_id=args["message_id"],
                folder=args.get("folder", "INBOX"),
            ),
        }
    if name == "search_messages":
        return {
            "account": account_id,
            "messages": driver.search_messages(
                query=args.get("query", ""),
                folder=args.get("folder", "INBOX"),
                limit=args.get("limit", 20),
            ),
        }
    if name == "create_draft":
        return {
            "account": account_id,
            **driver.create_draft(
                to=args["to"],
                subject=args.get("subject", ""),
                body=args.get("body", ""),
                cc=args.get("cc"),
                folder=args.get("folder", "Drafts"),
            ),
        }
    if name == "update_draft":
        return {
            "account": account_id,
            **driver.update_draft(
                draft_id=args["draft_id"],
                to=args["to"],
                subject=args.get("subject", ""),
                body=args.get("body", ""),
                cc=args.get("cc"),
                folder=args.get("folder", "Drafts"),
            ),
        }
    if name == "send_email":
        return {
            "account": account_id,
            **driver.send_email(
                to=args["to"],
                subject=args.get("subject", ""),
                body=args.get("body", ""),
                cc=args.get("cc"),
                bcc=args.get("bcc"),
            ),
        }
    if name == "reply_email":
        return {
            "account": account_id,
            **driver.reply_email(
                message_id=args["message_id"],
                body=args.get("body", ""),
                folder=args.get("folder", "INBOX"),
                reply_all=bool(args.get("reply_all", False)),
            ),
        }
    if name == "forward_email":
        return {
            "account": account_id,
            **driver.forward_email(
                message_id=args["message_id"],
                to=args["to"],
                note=args.get("note", ""),
                folder=args.get("folder", "INBOX"),
            ),
        }
    if name == "mark_read":
        return {"account": account_id, **driver.mark_read(message_id=args["message_id"], folder=args.get("folder", "INBOX"))}
    if name == "mark_unread":
        return {"account": account_id, **driver.mark_unread(message_id=args["message_id"], folder=args.get("folder", "INBOX"))}
    if name == "flag_message":
        return {
            "account": account_id,
            **driver.flag_message(
                message_id=args["message_id"],
                flagged=bool(args.get("flagged", True)),
                folder=args.get("folder", "INBOX"),
            ),
        }
    if name == "move_message":
        return {
            "account": account_id,
            **driver.move_message(
                message_id=args["message_id"],
                destination_folder=args["destination_folder"],
                folder=args.get("folder", "INBOX"),
            ),
        }
    if name == "archive_message":
        return {
            "account": account_id,
            **driver.archive_message(
                message_id=args["message_id"],
                folder=args.get("folder", "INBOX"),
                archive_folder=args.get("archive_folder", "Archive"),
            ),
        }
    if name == "delete_message":
        return {"account": account_id, **driver.delete_message(message_id=args["message_id"], folder=args.get("folder", "INBOX"))}
    if name == "download_attachment":
        return {
            "account": account_id,
            **driver.download_attachment(
                message_id=args["message_id"],
                filename=args["filename"],
                folder=args.get("folder", "INBOX"),
            ),
        }

    raise ValueError(f"Unknown mail tool `{name}`")


def _write_rpc(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main():
    router = MailRouter()
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:
            continue
        req_id = req.get("id")
        method = req.get("method")
        params = req.get("params") or {}

        if method == "initialize":
            _write_rpc(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "animus-mail", "version": "0.1.0"},
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/list":
            _write_rpc({"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}})
        elif method == "tools/call":
            tool_name = params.get("name", "")
            tool_args = params.get("arguments") or {}
            try:
                out = dispatch_tool(router, tool_name, tool_args)
                _write_rpc(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{"type": "text", "text": json.dumps(out, ensure_ascii=False)}],
                            "isError": False,
                        },
                    }
                )
            except Exception as exc:
                _write_rpc(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{"type": "text", "text": json.dumps({"error": str(exc)})}],
                            "isError": True,
                        },
                    }
                )
        elif req_id is not None:
            _write_rpc(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                }
            )


if __name__ == "__main__":
    main()
