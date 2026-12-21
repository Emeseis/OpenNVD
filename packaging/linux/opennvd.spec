%global debug_package %{nil}
%global _build_id_links none
%global source_date_epoch_from_changelog 0

Name:           opennvd
Version:        %{_app_version}
Release:        1%{?dist}
Summary:        Native desktop client for Intelbras NVD network video recorders
License:        MIT
URL:            https://github.com/Emeseis/OpenNVD

Suggests:       ffmpeg-free

%description
OpenNVD is a lightweight, open-source native desktop client for Intelbras NVD
network video recorders, built in Rust with egui and libmpv. Supports live
multi-camera RTSP views, presets, draggable split layouts, HDD recording
playback, PNG snapshots, and MP4/DAV clip export.

%install
rm -rf %{buildroot}
install -Dm755 "%{_binary_path}" "%{buildroot}%{_bindir}/opennvd"
install -Dm644 "%{_repo_root}/assets/opennvd.desktop" "%{buildroot}%{_datadir}/applications/opennvd.desktop"
install -Dm644 "%{_repo_root}/assets/opennvd.svg" "%{buildroot}%{_datadir}/icons/hicolor/scalable/apps/opennvd.svg"
install -Dm644 "%{_repo_root}/assets/opennvd.png" "%{buildroot}%{_datadir}/icons/hicolor/256x256/apps/opennvd.png"
install -Dm644 "%{_repo_root}/assets/io.github.emeseis.opennvd.metainfo.xml" "%{buildroot}%{_datadir}/metainfo/io.github.emeseis.opennvd.metainfo.xml"
install -Dm644 "%{_swcatalog_path}" "%{buildroot}%{_datadir}/swcatalog/xml/io.github.emeseis.opennvd.xml"
install -Dm644 "%{_repo_root}/LICENSE" "%{buildroot}%{_licensedir}/opennvd/LICENSE"
install -Dm644 "%{_repo_root}/README.md" "%{buildroot}%{_docdir}/opennvd/README.md"

%files
%license %{_licensedir}/opennvd/LICENSE
%doc %{_docdir}/opennvd/README.md
%{_bindir}/opennvd
%{_datadir}/applications/opennvd.desktop
%{_datadir}/icons/hicolor/scalable/apps/opennvd.svg
%{_datadir}/icons/hicolor/256x256/apps/opennvd.png
%{_datadir}/metainfo/io.github.emeseis.opennvd.metainfo.xml
%{_datadir}/swcatalog/xml/io.github.emeseis.opennvd.xml
