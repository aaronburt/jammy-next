"""Who may call the proxy (general_settings.custom_auth in config.yaml).

Two keys work:

- LITELLM_WORKSPACE_KEY, the workspace's key. It can only list models and make chat calls, so if something in the
  workspace reads it, it can't change the proxy, read its settings or reach any other route.
- LITELLM_MASTER_KEY, the proxy's own admin key. Only this container has it.

Everything else is refused. There is no spending cap: LiteLLM only enforces budgets with a database, so set a limit
at your provider instead.
"""

import hmac
import os

from fastapi import HTTPException, Request
from litellm.proxy._types import LitellmUserRoles, UserAPIKeyAuth

WORKSPACE_ROUTES = frozenset({"/chat/completions", "/v1/chat/completions", "/models", "/v1/models"})


def same(given: str, expected: str) -> bool:
    return bool(expected) and hmac.compare_digest(given.encode(), expected.encode())


async def user_api_key_auth(request: Request, api_key: str) -> UserAPIKeyAuth:
    key = api_key.removeprefix("Bearer ").strip()
    if same(key, os.environ.get("LITELLM_MASTER_KEY", "")):
        return UserAPIKeyAuth(api_key=key, user_role=LitellmUserRoles.PROXY_ADMIN)
    if same(key, os.environ.get("LITELLM_WORKSPACE_KEY", "")):
        if request.url.path.rstrip("/") not in WORKSPACE_ROUTES:
            raise HTTPException(status_code=403, detail="The workspace key can only list models and call them.")
        return UserAPIKeyAuth(api_key=key, key_alias="workspace", user_role=LitellmUserRoles.INTERNAL_USER)
    raise HTTPException(status_code=401, detail="Unknown key.")
