FROM rust:1.92-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends libpam0g-dev libclang-dev clang python3 && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home pamtest && echo 'pamtest:disposable-test-password' | chpasswd && printf 'auth required pam_unix.so\naccount required pam_unix.so\n' > /etc/pam.d/unftp-test
WORKDIR /work
ENV UNFTP_PAM_SERVICE=unftp-test UNFTP_PAM_USERNAME=pamtest UNFTP_PAM_PASSWORD=disposable-test-password
