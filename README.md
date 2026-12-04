# control-center (Rust)

Minha central de controle no Linux. É a versão para Hyprland do meu
[control-center](https://github.com/renanabade/control-center): um painel de terminal (ratatui) que abre
flutuando, com as cores do tema do sistema, e um serviço de fundo que cuida do resto.

Fiz para o meu setup e para o meu uso. Está público porque não há motivo para não estar, não porque seja um
projeto pensado para outras pessoas: as mensagens são em português, o código assume o meu ambiente e eu mudo o
que quiser quando quiser. Se servir para você, fique à vontade (licença MIT).

## O que faz

- **Lâmpadas Tuya / Smart Life**: local pela rede (protocolos 3.3 e 3.5), sem nuvem depois do login; Bluetooth
  para acordar a lâmpada quando o Wi-Fi dela dorme. Brilho, temperatura, cor, predefinições e timer.
- **Login por QR code**: o QR aparece no próprio terminal; o app busca as lâmpadas e as chaves da conta.
- **Cenas e agenda**: lâmpada, luz noturna, tela do notebook e monitores externos (DDC/CI) de uma vez, em horários
  marcados. A agenda nunca acende lâmpada apagada.
- **Telas**: brilho do notebook e dos monitores externos, luz noturna.
- **Controles** (DualSense, DualShock 4, Xbox): bateria, cor da luz e **emulação**: o controle de verdade fica preso
  e um controle virtual aparece para os jogos como Xbox 360 ou DualShock 4, com vibração. No modo automático,
  cada jogo usa a emulação escolhida para ele.

Toda a configuração é feita dentro do painel e fica em `~/.config/control-center/config.json`.

## Meu ambiente

O que o app espera encontrar, porque é o que eu tenho:

- Arch Linux com Hyprland iniciado pelo `uwsm`, Waybar e systemd de usuário
- `bluetoothd` (BlueZ), `notify-send`, `pkexec`, `ip` (iproute2)
- Monitores externos por DDC/CI (módulo `i2c-dev`)
- Acesso a `/dev/uinput` e `/dev/hidraw*` para a emulação e a luz dos controles; a regra de udev da luz o
  próprio painel mostra quando falta
- `float-tui`: um script meu que abre um programa de terminal numa janela flutuante. Qualquer terminal com uma
  regra de janela flutuante faz o mesmo (por exemplo `kitty --class floating -e control-center`)

## Como eu instalo

```sh
cargo build --release
install -m755 target/release/control-center ~/.local/bin/
install -Dm644 dist/control-center.service ~/.config/systemd/user/
install -Dm644 dist/control-center.desktop ~/.local/share/applications/
systemctl --user enable --now control-center
```

Na Waybar:

```jsonc
"custom/control-center": {
    "exec": "control-center barra", "return-type": "json",
    "interval": 5, "signal": 14,
    "on-click": "float-tui control-center",
    "on-click-right": "control-center alternar; pkill -RTMIN+14 waybar"
}
```

## Pelo terminal

```sh
control-center              # painel
control-center alternar     # liga/desliga as lâmpadas desta rede
control-center cena Noite
```

## Licença

MIT. Veja [LICENSE](LICENSE).
