.PHONY: grub-hostfs-read-test
grub-hostfs-read-test:
	$(CC) $(DEFS) $(kernel_exec_CPPFLAGS) $(CPPFLAGS) $(kernel_exec_CFLAGS) $(CFLAGS) \
		-ffunction-sections -fdata-sections -I/grub-source \
		/grub-hostfs-read-test.c $(grub_emu_LDFLAGS) $(LDFLAGS) \
		-Wl,--gc-sections ../libgrubkern.a lib/gnulib/libgnu.a \
		$(LIBINTL) $(LIBUTIL) $(LIBDEVMAPPER) $(LIBZFS) $(LIBNVPAIR) $(LIBGEOM) \
		-o /output/grub-hostfs-read-test
