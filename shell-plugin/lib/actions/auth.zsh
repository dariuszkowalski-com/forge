#!/usr/bin/env zsh

# Authentication action handlers

# Action handler: Login to provider
function _forge_action_login() {
    local input_text="$1"
    echo

    local provider
    provider=$(_forge_select_with_query "$input_text" provider)

    if [[ -n "$provider" ]]; then
        _forge_exec_interactive provider login "$provider" || return $?
        _forge_clear_session_model_for_provider "$provider"
    fi
}

# Drops the session model/provider set via :model once the given provider is
# the global default. A provider login writes the global config, which session
# overrides would otherwise keep masking. When the login was cancelled the
# global provider differs and the overrides are kept.
function _forge_clear_session_model_for_provider() {
    [[ -z "$_FORGE_SESSION_MODEL" && -z "$_FORGE_SESSION_PROVIDER" ]] && return 0

    # `config get provider` prints the display name (ZaiCoding) while the
    # selector returns the id (zai_coding), so compare letters and digits only.
    local active
    active=$($_FORGE_BIN config get provider 2>/dev/null)
    if [[ "${(L)active//[^[:alnum:]]/}" == "${(L)1//[^[:alnum:]]/}" ]]; then
        _FORGE_SESSION_MODEL=""
        _FORGE_SESSION_PROVIDER=""
    fi
}

# Action handler: Logout from provider
function _forge_action_logout() {
    local input_text="$1"
    echo

    local provider
    provider=$(_forge_select_with_query "$input_text" provider --configured)

    if [[ -n "$provider" ]]; then
        _forge_exec provider logout "$provider"
    fi
}
