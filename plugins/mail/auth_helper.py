"""Credential verification helper (`verify_command`) for plugins/mail."""
import imaplib
import json
import smtplib
import ssl
import sys

from router import resolve_imap_settings


def _verify_imap_smtp(fields):
    cfg = resolve_imap_settings(fields)
    email_addr = (cfg.get("email") or "").strip()
    password = cfg.get("password") or ""
    imap_host = (cfg.get("imap_host") or "").strip()
    smtp_host = (cfg.get("smtp_host") or "").strip()
    imap_port = int(cfg.get("imap_port") or 993)
    smtp_port = int(cfg.get("smtp_port") or 465)
    smtp_security = (cfg.get("smtp_security") or "ssl").strip().lower()

    if not email_addr or "@" not in email_addr:
        return {"ok": False, "error": "Please provide a valid email address."}
    if not password:
        return {"ok": False, "error": "Password or app authorization code is required."}
    if not imap_host:
        return {
            "ok": False,
            "error": "IMAP host is required (or choose a supported provider preset).",
        }

    ctx = ssl.create_default_context()
    try:
        with imaplib.IMAP4_SSL(imap_host, imap_port, ssl_context=ctx, timeout=15) as imap:
            imap.login(email_addr, password)
            imap.logout()
    except Exception as exc:
        return {"ok": False, "error": f"IMAP login failed ({imap_host}:{imap_port}): {exc}"}

    if smtp_host:
        try:
            if smtp_security == "starttls":
                with smtplib.SMTP(smtp_host, smtp_port, timeout=15) as smtp:
                    smtp.ehlo()
                    smtp.starttls(context=ctx)
                    smtp.ehlo()
                    smtp.login(email_addr, password)
            else:
                with smtplib.SMTP_SSL(smtp_host, smtp_port, context=ctx, timeout=15) as smtp:
                    smtp.login(email_addr, password)
        except Exception as exc:
            return {"ok": False, "error": f"SMTP login failed ({smtp_host}:{smtp_port}): {exc}"}

    secrets = {
        "email": email_addr,
        "password": password,
        "imap_host": imap_host,
        "imap_port": str(imap_port),
        "smtp_host": smtp_host,
        "smtp_port": str(smtp_port),
        "smtp_security": smtp_security,
        "preset": (cfg.get("preset") or "custom").strip().lower(),
    }
    return {
        "ok": True,
        "account_hint": f"{email_addr} (IMAP/SMTP)",
        "access_token": "",
        "secrets": secrets,
        "metadata": {
            "email": email_addr,
            "imap_host": imap_host,
            "smtp_host": smtp_host,
            "profile": "imap_smtp",
        },
    }


def _verify_webhook_only(fields):
    email_addr = (fields.get("email") or "").strip()
    provider = (fields.get("provider") or "auto").strip().lower() or "auto"
    signing_secret = (fields.get("signing_secret") or "").strip()
    if not email_addr:
        return {"ok": False, "error": "Recipient address or domain is required."}
    allowed_providers = {"auto", "cloudflare", "resend", "mailgun", "postmark", "generic"}
    if provider not in allowed_providers:
        return {
            "ok": False,
            "error": f"Unsupported webhook provider `{provider}`. Allowed: {', '.join(sorted(allowed_providers))}",
        }
    secrets = {"email": email_addr, "provider": provider}
    if signing_secret:
        secrets["signing_secret"] = signing_secret
    return {
        "ok": True,
        "account_hint": f"{email_addr} (Webhook/{provider})",
        "access_token": "",
        "secrets": secrets,
        "metadata": {
            "email": email_addr,
            "provider": provider,
            "profile": "webhook_only",
        },
    }


def main():
    try:
        payload = json.load(sys.stdin)
        fields = payload.get("fields") or {}
        profile = (fields.get("_profile_id") or "").strip().lower()
        if profile == "webhook_only" or (not profile and "password" not in fields and "provider" in fields):
            result = _verify_webhook_only(fields)
        else:
            result = _verify_imap_smtp(fields)
    except Exception as exc:
        result = {"ok": False, "error": f"Verification failed: {exc}"}
    sys.stdout.write(json.dumps(result) + "\n")
    sys.stdout.flush()
    sys.exit(0 if result.get("ok") else 1)


if __name__ == "__main__":
    main()
