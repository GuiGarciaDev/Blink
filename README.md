<p align="center"><img src="docs/banner.png" alt="Blink: share your screen and game sound with friends, straight from your PC to theirs. Press Ctrl+F9 and you're live." width="100%"></p>

<p align="center">
  <a href="https://github.com/GuiGarciaDev/Blink/releases/latest/download/Blink.exe"><img src="https://img.shields.io/badge/Download-Blink.exe-ECEDEF?style=for-the-badge" alt="Download Blink.exe"></a>
  <a href="https://github.com/GuiGarciaDev/Blink/releases"><img src="https://img.shields.io/github/v/release/GuiGarciaDev/Blink?style=for-the-badge&label=Version&color=313336" alt="Latest version"></a>
  <img src="https://img.shields.io/badge/Windows-10_%7C_11-2B2E3B?style=for-the-badge" alt="Windows 10 and 11">
</p>

<p align="center"><a href="#why-blink-exists">Why</a> · <a href="#get-started">Get started</a> · <a href="#how-it-works">How it works</a> · <a href="#build-it-yourself">Build</a> · <a href="#em-português">Português</a></p>

Blink is a small Windows app for showing your game to a few friends. It waits near the clock until you press a shortcut.
There is no account to create, and your video never passes through a server.

- **Quick:** two key presses to go live. Friends see the first picture about 0.2 seconds after they start watching, measured on one PC.
- **1080p at 60 fps, with sound:** your graphics card does the video work.
- **Direct and encrypted:** video goes from your PC to your friends' PCs, and nowhere else.
- **Kind to your game:** it watches for queues on your connection and lowers the quality before your ping suffers.
- **Just your friends:** rooms hold up to 4 people, and the only way in is an invite code from the room's creator.

<p align="center"><img src="docs/screens.png" alt="Choosing which friend to watch, the volume bar, and the settings page" width="100%"></p>

## Why Blink exists

On August 17, 2026, screen sharing and video calls on Discord [stopped working in Brazil](https://support.discord.com/hc/en-us/articles/42704051358359-Why-video-features-are-currently-unavailable-in-Brazil).
The country's data protection authority, the ANPD, had ordered Discord to suspend them during an investigation under the *ECA Digital*,
Brazil's law protecting children and teenagers online.

The reasons behind the order are serious: the ANPD acted after the death of a 13-year-old girl, and says Discord's safeguards were not enough.
Discord disagrees with the decision and says it goes further than needed by also cutting off adults.
In November 2026 the ANPD's board [kept the suspension in place](https://www.cnnbrasil.com.br/politica/conselho-da-anpd-mantem-suspensas-transmissoes-ao-vivo-do-discord-no-brasil/).

Meanwhile, groups of friends who only wanted to watch each other play lost a part of their evenings.
Blink was built in Brazil for them. It doesn't unlock or change Discord. It does one small thing: it shows your screen to people you personally invited.
There are no public rooms, no strangers and nothing to browse.

Voice still works on Discord, so the two go well together.

## Get started

1. **[Download Blink.exe](https://github.com/GuiGarciaDev/Blink/releases/latest/download/Blink.exe)** and open it. There is nothing to install. The first time, Blink offers a desktop icon, a place in Windows search, and starting with Windows.
2. Click **Invite** and send the code, such as `K7QM-2XRD`, to a friend. Make a new one for each friend.
3. Your friend opens Blink, clicks **Join with a code** and types it.
4. Press **`Ctrl+F9`** and pick what to share.

After that, everyone reconnects on their own. A code works once and expires after 48 hours.

> [!NOTE]
> Blink isn't signed with a paid certificate, so Windows may say it "protected your PC". If you downloaded it from this page,
> click **More info**, then **Run anyway**. You can also [build it yourself](#build-it-yourself).

### Shortcuts

| Key | What it does |
|---|---|
| `Ctrl+F9` | Share: press a number, or `Enter` for the window you're using. `S` turns sound on or off. Press `Ctrl+F9` again to stop |
| `Ctrl+F10` | Watch whoever is live. If several friends are, pick one |
| Mouse wheel, `Up` / `Down`, `M` | Volume from 0 to 200%, or mute. Remembered for each friend |
| `F11` or double-click | Full screen while watching |

You can change the first two in **Settings**. If another app already uses one, Blink adds `Shift` or `Alt` and shows you the result.

### What you need

- **Windows 11.** Windows 10 version 2004 or newer should work too, but hasn't been tested.
- **A graphics card that can encode H.264 video**, as nearly all from the last ten years can.
- **Upload speed:** up to 12 Mbps for each person watching. Blink adapts if you have less.

## How it works

```mermaid
flowchart LR
  subgraph you [Your PC]
    direction TB
    A[Windows captures<br>the game] --> B[Graphics card<br>makes the video]
  end
  B == "video and sound,<br>encrypted" ==> C[Friend 1]
  B ==> D[Friend 2]
  B ==> E[Friend 3]
  S([Public iroh servers]) -. "help the PCs<br>find each other" .- you
```

1. **Capture.** Blink uses Windows' own screen capture. It never touches the game's files or memory.
2. **Encode.** The graphics card turns each picture into H.264 video once, however many friends are watching.
3. **Send.** Each friend gets a direct, encrypted connection ([QUIC](https://en.wikipedia.org/wiki/QUIC), through [iroh](https://github.com/n0-computer/iroh)), which stays open while Blink runs. That's why a share starts so quickly.
4. **Adapt.** If data starts to queue on the way, Blink lowers the bitrate until the queue is gone, so an online game doesn't have to wait behind the video.

### Sound

- Sharing a **window** sends only that app's sound.
- Sharing a **screen** sends everything except Blink and the voice chat apps Discord, TeamSpeak and Mumble, so friends don't hear themselves.
  Discord in a browser can't be told apart from other tabs, so use its app.

### What others can see

- **Your friends** see what you share, and their PCs learn your IP address. That's how a direct connection works, so only invite people you trust.
- **Public servers run by the iroh project** look up invite codes and help two PCs find each other. They see your IP address
  and carry the first encrypted messages. **They never carry your video.** If no direct connection is possible, Blink tells you instead.
- **Nobody else.** Blink has no accounts, ads or usage tracking.

To avoid outside servers completely, start it with `Blink.exe --local-only`. Invite codes are then long, and it works on a home network,
or over the internet if your router forwards Blink's UDP port.

## If the live is choppy

- **Limit the game's frame rate** to a little less than it normally reaches. When a game uses all of the graphics card, Windows has no time left to capture it.
- **Choose Smooth in Settings.** It sends up to 720p and 7 Mbps instead of 1080p and 12 Mbps, which helps on slower internet.

With the graphics card completely full, sharing cost our test game about 5 to 7% of its frame rate. That comes from Windows' capture itself.

<details>
<summary><b>Advanced settings and files</b></summary>

Blink keeps its settings in `%APPDATA%\Blink\profile.json`: `name`, `max_kbps`, `fps`, `max_height`, `sound` and `port`. Quit Blink before editing it.

**Never share this file.** It holds the private key that proves you are you. The log beside it, `log.txt`, helps when something goes wrong,
but it can contain your friends' names.

Closing the window keeps Blink running. To quit, right-click the Blink icon near the clock.
</details>

## Build it yourself

You need [Rust](https://rustup.rs) and the Visual Studio C++ tools.

```powershell
git clone https://github.com/GuiGarciaDev/Blink.git
cd Blink
cargo build --release
```

The app ends up in `target\release\blink.exe`. Run the tests with `cargo test`. `build-release.ps1` makes the file on the download page.

Found a problem or have an idea? [Open an issue](https://github.com/GuiGarciaDev/Blink/issues). Bug reports and pull requests are welcome.

## License

Blink is open source under the [MIT License](LICENSE): use it, change it and share it, as long as you keep the copyright notice.
The libraries inside `Blink.exe` have their own licenses, listed in `THIRD-PARTY-LICENSES.txt` on the [download page](https://github.com/GuiGarciaDev/Blink/releases/latest).

## Em português

O Blink mostra a sua tela e o som do jogo para até três amigos, direto do seu PC para o deles, sem conta e sem servidor no meio do vídeo.

Ele nasceu depois de 17 de agosto de 2026, quando o compartilhamento de tela do Discord foi suspenso no Brasil por ordem da ANPD.
O Blink não desbloqueia o Discord: é um app separado, só para pessoas que você convidou.

1. **[Baixe o Blink.exe](https://github.com/GuiGarciaDev/Blink/releases/latest/download/Blink.exe)** e abra. Não precisa instalar. Na primeira vez, o Blink oferece criar um ícone na área de trabalho, aparecer na busca do Windows e iniciar com o Windows.
   Se o Windows mostrar um aviso, clique em **Mais informações** e depois em **Executar assim mesmo**.
2. Clique em **Invite** e mande o código para um amigo. Ele clica em **Join with a code** e digita o código.
3. Aperte **`Ctrl+F9`** para transmitir e **`Ctrl+F10`** para assistir.

Se a transmissão travar, limite um pouco o FPS do jogo ou escolha **Smooth** em **Settings**.

---

<sub>Blink is an independent project, not affiliated with Discord, the ANPD or the iroh project.</sub>
