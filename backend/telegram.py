"""Small outbound-only Telegram transport, shared with the independent watchdog."""

import http.client
import json
import re
import ssl


def valid_token(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9]{5,16}:[A-Za-z0-9_-]{25,128}", value) is not None


class DeliveryError(Exception):
    def __init__(self, message, retry_after=None):
        super().__init__(message)
        self.retry_after = retry_after


def send(token, chat_id, text, topic_id=None):
    # A fixed authority and no redirects: credentials can never follow an arbitrary URL.
    if not valid_token(token):
        raise DeliveryError("Invalid bot token")
    payload = {"chat_id": chat_id, "text": text[:4000], "link_preview_options": {"is_disabled": True}}
    if topic_id is not None:
        payload["message_thread_id"] = topic_id
    connection = http.client.HTTPSConnection("api.telegram.org", timeout=10, context=ssl.create_default_context())
    try:
        connection.request(
            "POST", f"/bot{token}/sendMessage", json.dumps(payload).encode(), {"Content-Type": "application/json"}
        )
        response = connection.getresponse()
        raw = response.read(65_537)
        try:
            data = json.loads(raw) if len(raw) <= 65_536 else {}
        except (ValueError, UnicodeError):
            data = {}
        if not isinstance(data, dict):
            data = {}
        code = data.get("error_code", response.status)
        if response.status == 200 and data.get("ok") is True:
            message_id = data.get("result", {}).get("message_id")
            if type(message_id) is int:
                return message_id
        if code == 429:
            delay = data.get("parameters", {}).get("retry_after", 30)
            raise DeliveryError("Telegram rate limit reached. Try again later.", min(3600, max(1, delay)) if type(delay) is int else 30)
        if code in (401, 404):
            raise DeliveryError("Invalid bot token. Update the token and try again.")
        if code == 403:
            raise DeliveryError("The bot cannot post to this chat. Start the bot or add it to the group.")
        if code == 400:
            raise DeliveryError("Check the chat ID and topic ID")
        raise DeliveryError("Telegram is temporarily unavailable", 30)
    except (OSError, http.client.HTTPException):
        # Do not propagate exception strings: they may contain request URLs and secrets.
        raise DeliveryError("Cannot reach Telegram", 30) from None
    finally:
        connection.close()
