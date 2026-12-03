# Release profile builds without debug info, so there is nothing to split out.
%global debug_package %{nil}

Name:           nautilus-flash
Version:        0.1.1
Release:        1%{?dist}
Summary:        Windows-style copy progress dialog and faster copy engine for Nautilus
License:        GPL-3.0-or-later
Source0:        %{name}-%{version}.tar.gz

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo >= 1.92
BuildRequires:  rust >= 1.92
BuildRequires:  gcc
BuildRequires:  pkgconfig(gtk4) >= 4.14
BuildRequires:  pkgconfig(libadwaita-1) >= 1.6
BuildRequires:  pkgconfig(gio-2.0) >= 2.80

Requires:       dbus
Requires:       gtk4%{?_isa} >= 4.14
Requires:       libadwaita%{?_isa} >= 1.6
Requires:       nautilus
Requires:       nautilus-python
Requires:       python3-gobject

%description
Replaces Nautilus' copy progress with a Windows-style dialog (pause, cancel,
live throughput chart, conflict resolution) backed by a parallel, reflink- and
copy_file_range-aware copy engine. Adds "Paste with Flash" and "Copy/Move to…
with Flash" menu items; Ctrl+V takeover is opt-in.

%prep
%autosetup -n %{name}-%{version}

%build
cargo build --release --locked -p flash-ui -p flash-cli

%check
cargo test --release --locked --workspace

%install
packaging/stage.sh --destdir %{buildroot} --bindir %{_bindir} --datadir %{_datadir} \
    --build-dir target/release

%files
%license LICENSE
%{_bindir}/nautilus-flash
%{_bindir}/flash-copy
%{_datadir}/dbus-1/services/io.github.nautilus_flash.Flash.service
%{_datadir}/applications/io.github.nautilus_flash.Flash.desktop
%{_datadir}/nautilus-python/extensions/nautilus_flash.py
%{_datadir}/nautilus-python/extensions/nautilus_flash_ext/

%changelog
* Thu Dec 03 2026 Alireza |S.N| <alireza6677@gmail.com> - 0.1.1-1
- Move never deletes data that was not copied or did not reach the device
- Fix CLI hang, relative CLI paths, long Keep Both names, duplicate paste

* Wed Dec 02 2026 Alireza |S.N| <alireza6677@gmail.com> - 0.1.0-1
- Initial package
