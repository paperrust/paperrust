#!/usr/bin/env bash
_CS_DEFAULT_URL="https://raw.githubusercontent.com/community-scripts/DevScripts/main"
_cs_boot="${COMMUNITY_SCRIPTS_CORE_DIR:-$(dirname "${BASH_SOURCE[0]}")/../../core}/core/build.func"
source "$_cs_boot" 2>/dev/null || source <(curl -fsSL "${COMMUNITY_SCRIPTS_CORE_URL:-https://raw.githubusercontent.com/community-scripts/core/main}/core/build.func")

# Copyright (c) 2021-2026 community-scripts ORG
# Author: PaperRust (paperrust)
# License: MIT | https://github.com/community-scripts/DevScripts/raw/main/LICENSE
# Source: https://paperrust.org | Github: https://github.com/paperrust/paperrust

APP="PaperRust"
var_tags="${var_tags:-document;management}"
var_cpu="${var_cpu:-2}"
var_ram="${var_ram:-2048}"
var_disk="${var_disk:-10}"
var_os="${var_os:-debian}"
var_version="${var_version:-13}"
var_arm64="${var_arm64:-no}" # release assets are linux-x86_64 only
var_unprivileged="${var_unprivileged:-1}"

header_info "$APP"
variables
color
catch_errors

function update_script() {
  header_info
  check_container_storage
  check_container_resources

  if [[ ! -d /opt/paperrust ]]; then
    msg_error "No PaperRust Installation Found!"
    exit
  fi

  if check_for_gh_release "paperrust" "paperrust/paperrust"; then
    msg_info "Stopping PaperRust"
    systemctl stop paperrust
    msg_ok "Stopped PaperRust"

    CLEAN_INSTALL=1 fetch_and_deploy_gh_release "paperrust" "paperrust/paperrust" "prebuild" "latest" "/opt/paperrust" "PaperRust-*-linux-x86_64.tar.gz"

    msg_info "Migrating PaperRust Database"
    if ! id -u paperrust &>/dev/null; then
      useradd --system --user-group --home-dir /opt/paperrust_data --no-create-home --shell /usr/sbin/nologin paperrust
    fi
    if grep -q '^User=root$' /etc/systemd/system/paperrust.service; then
      chown -R paperrust:paperrust /opt/paperrust_data
      chmod 750 /opt/paperrust_data
      chown root:paperrust /etc/paperrust.conf
      chmod 640 /etc/paperrust.conf
      sed -i 's/^User=root$/User=paperrust\nGroup=paperrust\nNoNewPrivileges=true/' /etc/systemd/system/paperrust.service
      systemctl daemon-reload
    fi
    cd /opt/paperrust
    $STD runuser -u paperrust -- /opt/paperrust/paperrust manage migrate
    msg_ok "Migrated PaperRust Database"

    msg_info "Starting PaperRust"
    systemctl start paperrust
    msg_ok "Started PaperRust"
    msg_ok "Updated successfully!"
  fi
  exit
}

start
build_container
description

msg_ok "Completed Successfully!\n"
echo -e "${CREATING}${GN}${APP} setup has been successfully initialized!${CL}"
echo -e "${INFO}${YW}Access it using the following URL:${CL}"
echo -e "${GATEWAY}${BGN}http://${IP}:8000${CL}"
