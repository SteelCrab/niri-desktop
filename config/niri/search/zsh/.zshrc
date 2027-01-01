# niri-search가 여는 터미널: 평소 설정을 읽은 뒤 고른 명령어를 입력줄에 써 둔다 (실행은 Enter)
ZDOTDIR=$HOME
[[ -r $HOME/.zshrc ]] && source $HOME/.zshrc
print -z -- "$NIRI_SEARCH_COMMAND "
unset NIRI_SEARCH_COMMAND
# ghostty가 셸이 쉬고 있는지 알게 한다. 이것이 없으면 창을 닫을 때마다 물어본다
[[ -n $GHOSTTY_RESOURCES_DIR && -r $GHOSTTY_RESOURCES_DIR/shell-integration/zsh/ghostty-integration ]] && source $GHOSTTY_RESOURCES_DIR/shell-integration/zsh/ghostty-integration
