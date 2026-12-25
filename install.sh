cargo build --release
install -Dm755 target/release/timergo ~/.local/bin/timergo
mkdir -p ~/.local/share/applications
cat > ~/.local/share/applications/timergo.desktop <<EOF
[Desktop Entry]
Type=Application
Name=timergo
Exec=$HOME/.local/bin/timergo
Icon=preferences-system-time
Terminal=false
Categories=Utility;
StartupWMClass=timergo
EOF
