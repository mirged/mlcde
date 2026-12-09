# Build:      make
# Install:    sudo make install                (PREFIX=/usr/local)
#             make install DESTDIR=/tmp/pkg PREFIX=/usr   (staging, packaging)
# Uninstall:  sudo make uninstall              (same PREFIX/DESTDIR as install)
# Debian:     cargo install cargo-deb && make deb

PREFIX    ?= /usr/local
DESTDIR   ?=
BINDIR    ?= $(PREFIX)/bin
DATADIR   ?= $(PREFIX)/share
MANDIR    ?= $(DATADIR)/man/man1
DOCDIR    ?= $(DATADIR)/doc/mlcde
# Display managers only look for sessions here, whatever the PREFIX.
XSESSIONS ?= /usr/share/xsessions
CARGO     ?= cargo
BIN        = target/release/mlcde

.PHONY: all build install uninstall deb check clean

all: build

build:
	$(CARGO) build --release --locked

# Doesn't build: run `make` as yourself first, then `sudo make install`.
install:
	@test -x $(BIN) || { echo "$(BIN) is missing: run 'make' first"; exit 1; }
	install -Dm755 $(BIN) $(DESTDIR)$(BINDIR)/mlcde
	install -Dm644 mlcde.desktop $(DESTDIR)$(XSESSIONS)/mlcde.desktop
	install -Dm644 doc/mlcde.1 $(DESTDIR)$(MANDIR)/mlcde.1
	install -Dm644 README.md doc/api.md -t $(DESTDIR)$(DOCDIR)
	install -Dm644 examples/init.lua examples/alacritty.toml -t $(DESTDIR)$(DOCDIR)/examples
	install -Dm644 lua/types/de.lua $(DESTDIR)$(DATADIR)/mlcde/types/de.lua

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/mlcde
	rm -f $(DESTDIR)$(XSESSIONS)/mlcde.desktop
	rm -f $(DESTDIR)$(MANDIR)/mlcde.1
	rm -rf $(DESTDIR)$(DOCDIR)
	rm -rf $(DESTDIR)$(DATADIR)/mlcde

deb: build
	$(CARGO) deb --no-build

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test

clean:
	$(CARGO) clean
