# Noli shell integration for zsh. Noli starts the shell with ZDOTDIR pointing
# here, so zsh reads these files instead of the user's. Each one loads the
# user's file of the same name exactly once, with the user's ZDOTDIR in
# effect, then points zsh back here for the next one. .zlogin restores the
# user's ZDOTDIR for good. Marks are installed by .zshrc.

# The mark secret is read from a private file, which is then emptied and
# removed by builtins only (no command found through PATH sees its name): it
# is never in the environment, so children can't inherit it, and the
# variable holding it is never exported.
typeset -g +x __noli_nonce=
if [[ -n ${NOLI_SHELL_MARK_FILE-} ]]; then
  # Never recreated: the server may already have removed it (a closed terminal).
  IFS= builtin read -r __noli_nonce < "$NOLI_SHELL_MARK_FILE" 2>/dev/null
  if [[ -n $__noli_nonce ]]; then builtin : >| "$NOLI_SHELL_MARK_FILE"; fi 2>/dev/null
  if builtin zmodload -F zsh/files b:zf_rm 2>/dev/null; then
    builtin zf_rm -f -- "$NOLI_SHELL_MARK_FILE"
    builtin zmodload -F zsh/files -b:zf_rm 2>/dev/null
  fi
fi
typeset -g __noli_zdotdir=$ZDOTDIR
typeset -g __noli_user_set= __noli_user_value= __noli_user_export=
if (( ${+NOLI_USER_ZDOTDIR} )); then
  __noli_user_set=1 __noli_user_value=$NOLI_USER_ZDOTDIR __noli_user_export=1
fi
unset NOLI_SHELL_MARK_FILE NOLI_USER_ZDOTDIR

# The user's ZDOTDIR, as they had it: set or not, exported or not.
__noli_user_dotdir() {
  if [[ -n $__noli_user_set ]]; then
    typeset -g ZDOTDIR=$__noli_user_value
    if [[ -n $__noli_user_export ]]; then export ZDOTDIR; else typeset -g +x ZDOTDIR; fi
  else
    unset ZDOTDIR
  fi
}
# Remember what the user's file left in ZDOTDIR; later files come from there.
__noli_capture() {
  if (( ${+ZDOTDIR} )); then
    __noli_user_set=1 __noli_user_value=$ZDOTDIR
    if [[ ${(t)ZDOTDIR} == *export* ]]; then __noli_user_export=1; else __noli_user_export=; fi
  else
    __noli_user_set= __noli_user_value= __noli_user_export=
  fi
}
# Point zsh back here, unexported: programs started meanwhile see the user's environment.
__noli_ours() {
  typeset -g ZDOTDIR=$__noli_zdotdir
  typeset -g +x ZDOTDIR
}

__noli_user_dotdir
if [[ ${ZDOTDIR:-$HOME} != "$__noli_zdotdir" && -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then builtin source "${ZDOTDIR:-$HOME}/.zshenv"; fi
__noli_capture
__noli_ours
