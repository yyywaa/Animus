"""Pure-stdlib stdio JSON-RPC 2.0 MCP server for Xuexitong (read-only + download).

Credentials arrive only through the environment injected by Animus Auth:
``ANIMUS_XXT_PHONE``, ``ANIMUS_XXT_PASSWORD``, ``ANIMUS_XXT_COOKIES`` and
``ANIMUS_XXT_DOWNLOAD_DIR``. There is deliberately no ``login`` tool.
"""

import json
import os
import sys

from chaoxing import ChaoxingClient

NOT_SIGNED_IN_MESSAGE = "Not signed in. Sign in from Plugin Center first."


def _client_from_env() -> ChaoxingClient:
    phone = (os.environ.get("ANIMUS_XXT_PHONE") or "").strip()
    password = os.environ.get("ANIMUS_XXT_PASSWORD") or ""
    cookies = os.environ.get("ANIMUS_XXT_COOKIES") or ""
    download_dir = (os.environ.get("ANIMUS_XXT_DOWNLOAD_DIR") or "").strip()
    if not phone and not password and not cookies:
        raise RuntimeError(NOT_SIGNED_IN_MESSAGE)
    return ChaoxingClient(
        phone,
        password,
        cookies_json=cookies,
        download_dir=download_dir,
    )


def _require_arg(args: dict, key: str):
    value = args.get(key)
    if value is None or (isinstance(value, str) and not value.strip()):
        raise ValueError(f"`{key}` is required")
    return value


def _as_bool(value) -> bool:
    if isinstance(value, bool):
        return value
    if isinstance(value, str):
        return value.strip().lower() in ("1", "true", "yes", "on")
    return bool(value)


def call_tool(client, name: str, args: dict):
    args = args if isinstance(args, dict) else {}
    if name == "get_profile":
        return client.fetch_profile()
    if name == "get_schedule":
        week = args.get("week")
        return client.fetch_schedule(int(week) if week not in (None, "") else 0)
    if name == "list_courses":
        return client.fetch_courses()
    if name == "list_materials":
        return client.fetch_materials(
            _require_arg(args, "course"),
            int(args.get("folder_data_id") or 0),
            str(args.get("folder_enc") or ""),
        )
    if name == "find_materials":
        return client.find_materials(
            _require_arg(args, "course"),
            _require_arg(args, "keyword"),
            int(args.get("max_depth") or 2),
        )
    if name == "list_homework":
        return client.fetch_homework(_require_arg(args, "course"))
    if name == "get_homework_detail":
        return client.fetch_homework_detail(
            _require_arg(args, "course"), _require_arg(args, "index")
        )
    if name == "get_homework_deadlines":
        return client.fetch_homework_deadlines(
            str(args.get("course") or ""),
            int(args.get("horizon_days") or 90),
        )
    if name == "list_exams":
        return client.fetch_exams()
    if name == "list_chapters":
        return client.fetch_chapters(_require_arg(args, "course"))
    if name == "get_progress_overview":
        return client.fetch_progress_overview()
    if name == "list_notices":
        return client.fetch_notices(
            _as_bool(args.get("unread_only", False)),
            int(args.get("limit") or 20),
            str(args.get("keyword") or ""),
        )
    if name == "list_pan_files":
        return client.fetch_pan_files(str(args.get("folder_id") or ""))
    if name == "download_material":
        return client.download_material(
            _require_arg(args, "course"),
            int(_require_arg(args, "data_id")),
            str(args.get("filename") or ""),
            str(args.get("sub_dir") or ""),
        )
    if name == "export_schedule_ics":
        return client.export_schedule_ics(
            str(args.get("filename") or "课表.ics"),
            str(args.get("sub_dir") or ""),
        )
    raise ValueError(f"Unknown tool: {name}")


TOOLS = [
    {
        "name": "get_profile",
        "description": "Get the signed-in Xuexitong profile (name, school, uid, fid, academic term).",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "get_schedule",
        "description": "Get the full-semester schedule, or one week with real dates when `week` is provided.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "week": {"type": "integer", "description": "Week number (1-based); omit for full semester."}
            },
        },
    },
    {
        "name": "list_courses",
        "description": "List enrolled Xuexitong courses with teacher and courseid/clazzid/cpi.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "list_materials",
        "description": "List files and folders in a course's materials area; supports folder drilling.",
        "inputSchema": {
            "type": "object",
            "required": ["course"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword or course selector."},
                "folder_data_id": {"type": "integer", "description": "Folder data id to drill into."},
                "folder_enc": {"type": "string", "description": "Folder enc value from list_materials."},
            },
        },
    },
    {
        "name": "find_materials",
        "description": "Recursively search a course's materials area by keyword.",
        "inputSchema": {
            "type": "object",
            "required": ["course", "keyword"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword."},
                "keyword": {"type": "string", "description": "Case-insensitive file/folder keyword."},
                "max_depth": {"type": "integer", "description": "Maximum folder depth (default 2)."},
            },
        },
    },
    {
        "name": "list_homework",
        "description": "List homework in a course with title, submission status and progress.",
        "inputSchema": {
            "type": "object",
            "required": ["course"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword."}
            },
        },
    },
    {
        "name": "get_homework_detail",
        "description": "Get details for one homework item (question count, full score, start/deadline, score).",
        "inputSchema": {
            "type": "object",
            "required": ["course", "index"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword."},
                "index": {"type": "integer", "description": "1-based index from list_homework."},
            },
        },
    },
    {
        "name": "get_homework_deadlines",
        "description": "Get pending homework deadlines across courses, sorted by deadline.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "course": {"type": "string", "description": "Optional course name keyword."},
                "horizon_days": {"type": "integer", "description": "Future horizon in days (default 90)."},
            },
        },
    },
    {
        "name": "list_exams",
        "description": "List exam arrangements with time, duration, status and score.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "list_chapters",
        "description": "Get a course's chapter tree and task-point completion progress.",
        "inputSchema": {
            "type": "object",
            "required": ["course"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword."}
            },
        },
    },
    {
        "name": "get_progress_overview",
        "description": "Get task-point completion progress for every course.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "list_notices",
        "description": "List notice-center items, optionally filtered by unread state or keyword.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "unread_only": {"type": "boolean", "description": "Only unread notices."},
                "limit": {"type": "integer", "description": "Maximum items (default 20)."},
                "keyword": {"type": "string", "description": "Filter title/content keyword."},
            },
        },
    },
    {
        "name": "list_pan_files",
        "description": "List personal cloud-drive files and folders; supports folder drilling.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "folder_id": {"type": "string", "description": "Folder id to list."}
            },
        },
    },
    {
        "name": "download_material",
        "description": "Download a course material into the sandboxed download directory.",
        "inputSchema": {
            "type": "object",
            "required": ["course", "data_id"],
            "properties": {
                "course": {"type": "string", "description": "Course name keyword."},
                "data_id": {"type": "integer", "description": "Material data id from list_materials."},
                "filename": {"type": "string", "description": "Optional safe file name."},
                "sub_dir": {"type": "string", "description": "Optional subdirectory inside download_dir."},
            },
        },
    },
    {
        "name": "export_schedule_ics",
        "description": "Export the full-semester schedule as an .ics calendar inside download_dir.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "filename": {"type": "string", "description": "Optional .ics file name."},
                "sub_dir": {"type": "string", "description": "Optional subdirectory inside download_dir."},
            },
        },
    },
]


def handle_request(request, client=None) -> dict:
    method = request.get("method") if isinstance(request, dict) else None
    if method == "initialize":
        return {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "xuexitong", "version": "0.1.0"},
        }
    if method == "tools/list":
        return {"tools": TOOLS}
    if method == "tools/call":
        params = request.get("params") or {}
        name = params.get("name")
        args = params.get("arguments") or {}
        try:
            if client is None:
                client = _client_from_env()
            data = call_tool(client, name, args)
            return {
                "content": [
                    {
                        "type": "text",
                        "text": json.dumps(data, ensure_ascii=False, default=str),
                    }
                ]
            }
        except Exception as exc:
            return {
                "isError": True,
                "content": [{"type": "text", "text": str(exc)}],
            }
    raise ValueError("Unsupported request")


def main() -> None:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except Exception:
            continue
        if not isinstance(request, dict) or "id" not in request:
            continue
        try:
            result = handle_request(request)
        except Exception as exc:
            result = {
                "isError": True,
                "content": [{"type": "text", "text": str(exc)}],
            }
        print(
            json.dumps(
                {"jsonrpc": "2.0", "id": request["id"], "result": result},
                ensure_ascii=False,
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
