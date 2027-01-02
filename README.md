# niri-desktop

[niri](https://github.com/niri-wm/niri)에 얹는 한국어 데스크톱입니다.
상단 바, 독, 검색, 제어센터, 설정, 잠금 화면을 Rust 프로그램 하나가 그립니다.

[English](docs/en.md)

![터미널을 검색해 열고 편집기에 글을 쓴 뒤 전체 창을 한눈에 보는 모습](docs/hero.gif)

## 바로 써 보기

Docker만 있으면 설치하지 않고 브라우저에서 써 볼 수 있습니다.

```sh
docker run --rm -p 127.0.0.1:6080:6080 ghcr.io/steelcrab/niri-desktop
```

<http://localhost:6080>을 여세요. 맥에서는 ⌘, 윈도우와 리눅스에서는 왼쪽 Alt가 Super입니다. 잠금 암호는 `niri`입니다.
접속 암호가 없으니 `127.0.0.1`은 빼지 마세요. 빼면 같은 네트워크의 누구나 이 화면을 쓸 수 있습니다.

[브라우저가 가져가는 키와 한글 입력](docs/ko.md#브라우저에서-써-보기)

## 기능

Super는 윈도우 키입니다. 화면과 맥 키보드에서는 Super가 ⌘, Alt가 ⌥입니다.

### 검색

**Super + D**로 앱, 단축키, 명령어를 찾습니다. 한/영 전환을 잊고 쳐도 찾습니다.

![캡처, top, 시계를 차례로 검색하는 모습](docs/search.gif)

### 독

고정하지 않은 앱도 켜 두면 구분선 오른쪽에 나타납니다. 왼쪽으로 끌면 고정되고, `+`로도 앱을 넣고 뺍니다.

![시계를 끌어 고정하고 계산기를 추가하는 모습](docs/dock.gif)

### 작업공간

번호 옆에 열린 앱이 보입니다. 크롬과 파이어폭스의 작은 동영상 창(PiP)은 작업공간을 옮겨도 따라옵니다.

![작업공간을 옮겨도 동영상 창이 따라오는 모습](docs/workspaces.gif)

### 제어센터

**Super + Shift + C**로 와이파이, 블루투스, 소리, 밝기, 전원 모드, 음악을 다룹니다.
상단 바의 계기판 아이콘을 누르면 CPU, 메모리, 온도가 보입니다.

![CPU와 온도를 보고 와이파이 목록, 소리, 전원 모드를 다루는 모습](docs/control.gif)

### 달력과 알림

가운데 시계를 누르면 달력, 지난 알림, 방해 금지가 나옵니다.

![알림이 오고 달력에서 확인한 뒤 지우는 모습](docs/calendar.gif)

### 화면 캡처

**Ctrl + Alt + S**로 영역, 창, 화면 전체를 찍습니다. 3초나 10초 뒤에 찍을 수도 있습니다.

![영역을 골라 캡처하는 모습](docs/capture.gif)

### 배경화면

배경을 오른쪽 클릭해 사진을 고르고 확대, 밝기, 흐림, 색 진하기를 맞춥니다.

![배경 사진을 바꾸고 흐리게 만드는 모습](docs/wallpaper.gif)

### 라이트와 다크

제어센터에서 한 번에 바꿉니다. 시스템 색상 모드를 따르는 앱도 함께 바뀝니다.

![다크 모드를 켰다 끄는 모습](docs/dark.gif)

### 설정

배율과 해상도, 독 크기, 창 사이 간격, 마우스, 키보드, 네트워크, 절전을 한곳에서 바꿉니다.

![독 크기와 창 사이 간격을 바꾸고 네트워크 탭을 여는 모습](docs/settings.gif)

### 잠금

**Super + Alt + L**이나 전원 메뉴로 잠그고 계정 암호로 풉니다. 자동 잠금은 설정에서 시간을 고르면 켜집니다.

![화면을 잠갔다 푸는 모습](docs/lock.gif)

### 단축키 안내

독의 키보드 아이콘을 누르고 단축키에 마우스를 올리면 동작을 미리 보여 줍니다. 모두 27개입니다.

![단축키 동작을 미리 보는 모습](docs/shortcuts.gif)

## 설치

niri 26.12와 Rust, [몇 가지 프로그램과 글꼴](docs/ko.md#설치)이 필요합니다.

```sh
git clone https://github.com/SteelCrab/niri-desktop.git
cd niri-desktop
cargo build --release --locked
target/release/niri-desktop --dry-run
target/release/niri-desktop --install
```

`--dry-run`은 설치될 파일만 보여 줍니다.
이미 있는 파일이 하나라도 있으면 아무것도 바꾸지 않고 멈추니, 먼저 다른 곳으로 옮기세요.
설치가 끝나면 로그아웃하고 로그인 화면에서 **Niri**를 고르세요.

## 단축키

| 키 | 동작 |
| --- | --- |
| Super + T | 터미널 |
| Super만 눌렀다 떼기 | 전체 창 한눈에 보기 |
| Super + 방향키 | 다른 창으로 이동 |
| Super + Q | 창 닫기 |
| Super + F | 열 너비 최대화 |
| Super + 1–9 | 작업공간 이동 |

나머지는 [단축키 표](docs/ko.md#단축키)에 있습니다.

## 더 보기

- [자세한 사용법](docs/ko.md)
- [맥에서 접속하는 RDP 서버](https://github.com/SteelCrab/niri-desktop/tree/legacy/rdp)

화면 속 파일, 알림, 음악, 네트워크 정보는 지어낸 것입니다.
[config.kdl](config/niri/config.kdl)은 niri 기본 설정(© 2024 YaLTeR)을 고친 것이며 [GPL-3.0-or-later](LICENSES/GPL-3.0-or-later.txt)를 따릅니다.
