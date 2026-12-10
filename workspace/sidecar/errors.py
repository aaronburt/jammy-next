"""Provider errors, worded the way the page shows them."""
import json

from pydantic_ai import ModelAPIError, ModelHTTPError


def explain(error: Exception) -> str:
    """Provider errors are shown as they come: the status and the body the provider sent."""
    if isinstance(error, ModelHTTPError):
        body = error.body if isinstance(error.body, str) else json.dumps(error.body, ensure_ascii=False)
        return f"The model provider returned {error.status_code}: {body}"
    if isinstance(error, ModelAPIError):
        return f"Could not reach the model provider: {error.message}"
    return f"{type(error).__name__}: {error}"
