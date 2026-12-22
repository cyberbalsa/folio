PW1_TOOLS_VERSION = 1
PW1_TOOLS_SITE = $(BR2_EXTERNAL_PW1_USERSPACE_PATH)/package/pw1-tools/src
PW1_TOOLS_SITE_METHOD = local
PW1_TOOLS_LICENSE = GPL-2.0-only

define PW1_TOOLS_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/pw1-wifi $(TARGET_DIR)/usr/sbin/pw1-wifi
	$(INSTALL) -D -m 0755 $(@D)/pw1-frontlight $(TARGET_DIR)/usr/sbin/pw1-frontlight
	$(INSTALL) -D -m 0755 $(@D)/folio-transfer $(TARGET_DIR)/usr/sbin/folio-transfer
	$(INSTALL) -D -m 0644 $(@D)/www/index.html $(TARGET_DIR)/usr/share/folio/www/index.html
	$(INSTALL) -D -m 0755 $(@D)/www/cgi-bin/upload.cgi $(TARGET_DIR)/usr/share/folio/www/cgi-bin/upload.cgi
endef

$(eval $(generic-package))
