# Noli shell integration for bash. Noli starts bash as `bash --login
# --noprofile`, so it is a login shell (login_shell on, .bash_logout runs at
# exit) that reads no startup file by itself, with PROMPT_COMMAND set (and
# exported) to source this file. Nothing of the user's runs before it: it
# runs at the first prompt and
# 1. reads the mark secret from its private file and empties the file, so no
#    program a startup file launches can see it;
# 2. loads /etc/profile and the first of ~/.bash_profile, ~/.bash_login and
#    ~/.profile, exactly as a login shell does, and runs the PROMPT_COMMAND
#    they set for this first prompt;
# 3. marks when readline starts reading a command line (B, at the end of PS1,
#    from the last PROMPT_COMMAND entry) and when one was accepted (C, PS0;
#    bash 4.4 or later).
# The secret is never in an exported variable: PS1 and PS0 only name the
# unexported `__noli_b`/`__noli_c`, and they are set with `set -a` suspended.

# Options inherited through SHELLOPTS are off (allexport; the server gives no
# integration to a tracing or POSIX-mode bash, so xtrace and verbose are moot)
# while the secret is handled, and the variable holding it is declared
# unexported before it is assigned.
__noli_options=$-
set +a +x +v
declare +x __noli_nonce= __noli_file=${NOLI_SHELL_MARK_FILE-}
unset NOLI_SHELL_MARK_FILE PROMPT_COMMAND
if [ -n "$__noli_file" ]; then
  # Emptied by a redirection, not a command: nothing found through PATH sees
  # its name. The server removes the empty file when the terminal closes; it
  # is never recreated once the server removed it.
  IFS= read -r __noli_nonce < "$__noli_file" 2>/dev/null
  if [ -n "$__noli_nonce" ]; then >| "$__noli_file"; fi 2>/dev/null
fi
unset __noli_file
case $__noli_options in *a*) set -a ;; esac
case $__noli_options in *x*) set -x ;; esac
case $__noli_options in *v*) set -v ;; esac

# The login files, as `bash --login` reads them.
if [ -r /etc/profile ]; then . /etc/profile; fi
if [ -r ~/.bash_profile ]; then . ~/.bash_profile
elif [ -r ~/.bash_login ]; then . ~/.bash_login
elif [ -r ~/.profile ]; then . ~/.profile
fi

__noli_options=$-
set +a +x +v
export -n __noli_nonce __noli_options

# Marks need PS1 and PS0 parameter expansion (`promptvars`, on by default).
if [ -n "$__noli_nonce" ] && shopt -q promptvars; then
  __noli_b=$'\e]133;B;noli='"$__noli_nonce"$'\a'
  __noli_c=$'\e]133;C;noli='"$__noli_nonce"$'\a'
  export -n __noli_b __noli_c
  # Runs last in PROMPT_COMMAND, after any prompt framework rebuilt PS1.
  __noli_prompt() {
    local status=$?
    export -n __noli_nonce __noli_b __noli_c
    PS1="${PS1%'\[${__noli_b}\]'}"'\[${__noli_b}\]'
    if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
      PS0="${PS0-}"
      PS0="${PS0%'${__noli_c}'}"'${__noli_c}'
    fi
    return "$status"
  }
fi

# The PROMPT_COMMAND the login files set, for this first prompt (bash runs
# it from the next one), with their options in effect.
case $__noli_options in *a*) set -a ;; esac
if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
  for __noli_command in "${PROMPT_COMMAND[@]}"; do eval "$__noli_command"; done
  unset __noli_command
elif [ -n "${PROMPT_COMMAND-}" ]; then
  eval "$PROMPT_COMMAND"
fi
set +a

if declare -F __noli_prompt >/dev/null; then
  # Nested shells would not have the function it names.
  export -n PROMPT_COMMAND 2>/dev/null
  if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND+=(__noli_prompt)
  else
    PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__noli_prompt"
  fi
  __noli_prompt
fi

case $__noli_options in *a*) set -a ;; esac
case $__noli_options in *x*) set -x ;; esac
case $__noli_options in *v*) set -v ;; esac
unset __noli_options
