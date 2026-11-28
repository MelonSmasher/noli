# Noli shell integration: loads the user's .zlogin (see .zshenv), then leaves
# the user's ZDOTDIR in place for the session and nested shells.
__noli_user_dotdir
if [[ ${ZDOTDIR:-$HOME} != "$__noli_zdotdir" && -r ${ZDOTDIR:-$HOME}/.zlogin ]]; then builtin source "${ZDOTDIR:-$HOME}/.zlogin"; fi
__noli_capture
__noli_user_dotdir
unfunction __noli_user_dotdir __noli_capture __noli_ours
unset __noli_zdotdir __noli_user_set __noli_user_value __noli_user_export
