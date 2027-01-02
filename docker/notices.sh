# The copyright notices of every library that was built into the program in the current folder.
find ~/.cargo/registry/src ~/.cargo/git/checkouts vendor -maxdepth 3 -type f \
	\( -iname 'licen*' -o -iname 'copy*' -o -iname 'notice*' -o -iname 'unlicense*' \) -print0 2> /dev/null | sort -z | xargs -0 tail -n +1
