# Noli shell integration: loads the user's .zshrc (see .zshenv), then marks
# when zsh's line editor starts reading a command line (B) and accepts it
# (C). The hooks join any the user's configuration installed. Only the
# command line is marked: `vared`, continuation lines and `select` read input
# through the same hooks with another $CONTEXT, and are never marked.
__noli_user_dotdir
if [[ ${ZDOTDIR:-$HOME} != "$__noli_zdotdir" && -r ${ZDOTDIR:-$HOME}/.zshrc ]]; then builtin source "${ZDOTDIR:-$HOME}/.zshrc"; fi
__noli_capture
__noli_ours

if [[ -n $__noli_nonce && -o interactive && -o zle ]] && autoload -Uz add-zle-hook-widget 2>/dev/null; then
  __noli_line_init() { [[ $CONTEXT == start ]] && builtin printf '\e]133;B;noli=%s\a' "$__noli_nonce"; return 0; }
  __noli_line_finish() { builtin printf '\e]133;C;noli=%s\a' "$__noli_nonce"; }
  add-zle-hook-widget zle-line-init __noli_line_init
  add-zle-hook-widget zle-line-finish __noli_line_finish
fi

# Not a login shell: no .zlogin follows, so finish here.
if [[ ! -o login ]]; then
  __noli_user_dotdir
  unfunction __noli_user_dotdir __noli_capture __noli_ours
  unset __noli_zdotdir __noli_user_set __noli_user_value __noli_user_export
fi
