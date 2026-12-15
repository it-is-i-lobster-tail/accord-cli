"""Run inside the installed Hermes environment. Return only catalog identifiers."""
import json
from hermes_cli.env_loader import load_hermes_dotenv

load_hermes_dotenv()
from hermes_cli import models
from hermes_cli.auth import get_auth_status

providers = {}
unknown = False
for row in models.list_available_providers():
    pid = row["id"]
    if not row.get("authenticated") or pid in providers:
        continue
    try:
        status = get_auth_status(pid)
        if not status.get("logged_in") or status.get("free_tier"):
            continue
    except Exception:
        unknown = True
        continue
    providers[pid] = []
    try:
        # Hermes's Anthropic picker also suggests aliases absent from the
        # provider response. Prefer the account listing for that adapter.
        if pid == "anthropic" and hasattr(models, "_fetch_anthropic_models"):
            from hermes_cli.runtime_provider import anthropic_catalog_route
            route = anthropic_catalog_route(models._get_model_config_dict())
            ids = models._fetch_anthropic_models(**route)
        else:
            ids = models.cached_provider_model_ids(pid)
        providers[pid] = list(dict.fromkeys(ids or []))[:1000]
    except Exception:
        # A catalog outage doesn't mean the provider is signed out.
        pass

print(json.dumps({"providers": providers, "login": True if providers else None if unknown else False}))
