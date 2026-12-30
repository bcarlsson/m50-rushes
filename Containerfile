FROM registry.fedoraproject.org/fedora:44
RUN dnf install -y --setopt=install_weak_deps=False gcc gcc-c++ make rust cargo webkit2gtk4.1-devel openssl-devel librsvg2-devel gtk3-devel file && dnf clean all
