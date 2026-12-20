e2e_log_matches() {
  perl -pe 's/\e\[[0-?]*[ -\/]*[@-~]//g' "$1" | grep -q -- "$2"
}
