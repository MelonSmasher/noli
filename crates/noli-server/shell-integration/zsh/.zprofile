# Noli shell integration: loads the user's .zprofile (see .zshenv).
__noli_user_dotdir
if [[ ${ZDOTDIR:-$HOME} != "$__noli_zdotdir" && -r ${ZDOTDIR:-$HOME}/.zprofile ]]; then builtin source "${ZDOTDIR:-$HOME}/.zprofile"; fi
__noli_capture
__noli_ours
