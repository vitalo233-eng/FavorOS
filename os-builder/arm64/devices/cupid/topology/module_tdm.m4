dnl SPDX-License-Identifier: BSD-3-Clause
dnl Legacy AudioReach TDM sink (MODULE_ID_TDM_SINK, 0x0700100E). The SM8450
dnl ADSP firmware has this module but not the newer Audio IF one. The kernel
dnl (legacy TDM support) reads the interface type, index, data format and
dnl lane mask from the I2S and Audio IF tokens, the framing from the latter.
dnl After dianqk/nixos-android-devices pkgs/marble/audio/module_tdm.m4.
include(`util/util.m4') dnl
define(`MODULE_ID_TDM_SINK', `0x0700100E') dnl
dnl
dnl AR_MODULE_TDM_RX(index, sgidx, container-idx, iid, maxip-ports, max-op-ports,
dnl	src-port, dst-port, hw-if-type, hw-if-idx, fmt, sd-line-idx,
dnl	sync-src, data-out-enable, slot-mask, nslots, slot-width,
dnl	sync-mode, invert-sync, sync-data-delay, stream-name, dst-iid)
define(`AR_MODULE_TDM_RX',
`'
`SectionVendorTuples."NAME_PREFIX.tdm_rx$1_tuples" {'
`        tokens "audioreach_tokens"'
`'
`        tuples."word.u32_data" {'
`                AR_TKN_U32_MODULE_INSTANCE_ID STR($4)'
`                AR_TKN_U32_MODULE_ID STR(MODULE_ID_TDM_SINK)'
`                AR_TKN_U32_MODULE_MAX_IP_PORTS STR($5)'
`                AR_TKN_U32_MODULE_MAX_OP_PORTS STR($6)'
`                AR_TKN_U32_MODULE_SRC_OP_PORT_ID STR($7)'
`                AR_TKN_U32_MODULE_DST_IN_PORT_ID STR($8)'
`                AR_TKN_U32_MODULE_SRC_INSTANCE_ID STR($4)'
`                AR_TKN_U32_MODULE_DST_INSTANCE_ID STR($22)'
`                AR_TKN_U32_MODULE_HW_IF_TYPE STR($9)'
`                AR_TKN_U32_MODULE_HW_IF_IDX STR($10)'
`                AR_TKN_U32_MODULE_FMT_DATA STR($11)'
`                AR_TKN_U32_MODULE_ACTIVE_LANE_MASK STR($12)'
`                AR_TKN_U32_MODULE_SYNC_SRC STR($13)'
`                AR_TKN_U32_MODULE_CTRL_DATA_OUT_ENABLE STR($14)'
`                AR_TKN_U32_MODULE_SLOT_MASK STR($15)'
`                AR_TKN_U32_MODULE_NSLOTS_PER_FRAME STR($16)'
`                AR_TKN_U32_MODULE_SLOT_WIDTH STR($17)'
`                AR_TKN_U32_MODULE_SYNC_MODE STR($18)'
`                AR_TKN_U32_MODULE_CTRL_INVERT_SYNC_PULSE STR($19)'
`                AR_TKN_U32_MODULE_CTRL_SYNC_DATA_DELAY STR($20)'
`        }'
`}'
`'
`SectionData."NAME_PREFIX.tdm_rx$1_data" {'
`        tuples "NAME_PREFIX.tdm_rx$1_tuples"'
`}'
`'
`SectionWidget."NAME_PREFIX.tdm_rx$1" {'
`        index STR($1)'
`        type "aif_in"'
`        no_pm "true"'
`        stream_name "$21"'
`        subseq "10"'
`        data ['
`                "NAME_PREFIX.sub_graph$2_data"'
`                "NAME_PREFIX.container$3_data"'
`                "NAME_PREFIX.tdm_rx$1_data"'
`        ]'
`}') dnl
