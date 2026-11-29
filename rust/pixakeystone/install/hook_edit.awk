# Rewrites the boot hook: removes any existing pixaks block and, unless remove=1, inserts the
# snippet (file given as -v snip=...) before the final `exit 0` (anything after exit never runs).
# The original final exit line is kept as it was; if there is none, nothing is appended.
/^# >>> pixaks/ { skip = 1 }
!skip { lines[++n] = $0 }
/^# <<< pixaks/ { skip = 0; next }
END {
  last = n
  while (last > 0 && lines[last] ~ /^[ \t]*$/) last--
  has_exit = (last > 0 && lines[last] ~ /^[ \t]*exit[ \t]+0[ \t]*$/)
  cut = has_exit ? last : n + 1
  for (i = 1; i < cut; i++) print lines[i]
  if (remove != 1) {
    while ((getline l < snip) > 0) print l
  }
  if (has_exit) print lines[last]
}
