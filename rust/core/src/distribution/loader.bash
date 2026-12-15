# Data Mate shell activation
case :$PATH: in
  *:@BIN@:*) ;;
  *) export PATH=@BIN@:"$PATH" ;;
esac
if [[ $- == *i* && -t 0 && -t 2 ]] && ! typeset -f __data_mate_autostart_notice >/dev/null; then
  __data_mate_autostart_notice() {
    local marker=@MARKER@ attempt report
    [[ -f "$marker" && ! -L "$marker" ]] || return 0
    { IFS= read -r @READ_LIMIT@ attempt < "$marker"; } 2>/dev/null || return 0
    [[ -n "$attempt" && "$attempt" != "${__data_mate_notice_seen-}" ]] || return 0
    report=$(@EXECUTABLE@ __autostart-notice 2>/dev/null) || return 0
    case "$report" in
      "$attempt "*) printf '%s\n' "${report#* }" >&2 ;;
      '') ;;
      *) return 0 ;;
    esac
    __data_mate_notice_seen=$attempt
    return 0
  }

  # Keep existing prompt commands in order, including Bash 5.1+ arrays.
  case $(declare -p PROMPT_COMMAND 2>/dev/null) in
    'declare -'*r*' PROMPT_COMMAND'*) ;;
    'declare -'*a*' PROMPT_COMMAND'*)
      if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
        PROMPT_COMMAND+=(__data_mate_autostart_notice)
      else
        PROMPT_COMMAND="${PROMPT_COMMAND-}"$'\n__data_mate_autostart_notice'
      fi
      export DATA_MATE_REMINDER_SHELL="$$:"@ROOT@
      ;;
    *)
      PROMPT_COMMAND="${PROMPT_COMMAND-}"$'\n__data_mate_autostart_notice'
      export DATA_MATE_REMINDER_SHELL="$$:"@ROOT@
      ;;
  esac
fi
[ ! -r @COMPLETION@ ] || source @COMPLETION@
