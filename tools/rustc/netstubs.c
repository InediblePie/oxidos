/* Network library stand-ins for rustos (M18e). The real libcurl, libgit2, libssh2 and nghttp2 are not
 * built (there are no sockets yet, M19), but cargo's Rust -sys crates still reference their symbols.
 * Everything here fails at run time: functions return -1 / NULL, init functions succeed so that a
 * program that never touches the network (offline `cargo build`) starts normally.
 * Remove this file and build the real libraries when the network stack exists. */
#include <stddef.h>

static const char MSG[] = "networking is not implemented on rustos yet";
static struct { const char *message; int klass; } last_error = { MSG, 0 };
static const char VERSION[] = "0.0.0-rustos-stub";
static const char HOST[] = "x86_64-unknown-rustos";
/* curl_version_info_data: age, version, version_num, host, ... (all other fields zero) */
static long version_info[32];
static void init_version(void) __attribute__((constructor));
static void init_version(void) { version_info[1] = (long)VERSION; version_info[3] = (long)HOST; }

void curl_easy_cleanup() {}
int curl_easy_getinfo() { return -1; }
void *curl_easy_init() { return NULL; }
int curl_easy_perform() { return -1; }
int curl_easy_reset() { return -1; }
int curl_easy_setopt() { return -1; }
const char *curl_easy_strerror(int c) { (void)c; return MSG; }
void curl_formfree() {}
int curl_global_init(long flags) { (void)flags; return 0; }
int curl_multi_add_handle() { return -1; }
void curl_multi_cleanup() {}
int curl_multi_info_read() { return -1; }
void *curl_multi_init() { return NULL; }
int curl_multi_perform() { return -1; }
int curl_multi_remove_handle() { return -1; }
int curl_multi_setopt() { return -1; }
const char *curl_multi_strerror(int c) { (void)c; return MSG; }
int curl_multi_timeout() { return -1; }
int curl_multi_wait() { return -1; }
void *curl_slist_append() { return NULL; }
void curl_slist_free_all() {}
void *curl_version_info(int age) { (void)age; return version_info; }
void *git_blob_rawcontent() { return NULL; }
unsigned long git_blob_rawsize() { return 0; }
int git_branch_lookup() { return -1; }
void git_buf_dispose() {}
int git_checkout_init_options() { return -1; }
int git_clone() { return -1; }
int git_clone_init_options() { return -1; }
void git_commit_free() {}
int git_commit_lookup() { return -1; }
int git_commit_tree() { return -1; }
void git_config_free() {}
int git_config_get_bool() { return -1; }
int git_config_get_string_buf() { return -1; }
int git_config_new() { return -1; }
int git_config_open_default() { return -1; }
int git_config_set_bool() { return -1; }
int git_cred_default_new() { return -1; }
int git_cred_ssh_key_from_agent() { return -1; }
int git_cred_username_new() { return -1; }
int git_cred_userpass_plaintext_new() { return -1; }
void git_error_clear(void) {}
const void *git_error_last(void) { return &last_error; }
int git_error_set_str(int klass, const char *s) { (void)klass; (void)s; return -1; }
int git_ignore_path_is_ignored() { return -1; }
int git_libgit2_features(void) { return 0; }
int git_libgit2_init(void) { return 1; }
int git_libgit2_opts(int opt, ...) { (void)opt; return 0; }
void git_libgit2_version(int *a, int *b, int *c) { *a = 0; *b = 0; *c = 0; }
void git_object_free() {}
void *git_object_id() { return NULL; }
int git_object_lookup() { return -1; }
int git_object_peel() { return -1; }
int git_object_type() { return -1; }
int git_odb_exists_prefix() { return -1; }
void git_odb_free() {}
int git_oid_equal() { return -1; }
int git_oid_fromstrn() { return -1; }
void *git_oid_tostr() { return NULL; }
void git_reference_free() {}
int git_reference_name_to_id() { return -1; }
void *git_reference_target() { return NULL; }
int git_remote_create_anonymous() { return -1; }
int git_remote_fetch() { return -1; }
void git_remote_free() {}
int git_remote_init_callbacks() { return -1; }
int git_repository_config() { return -1; }
int git_repository_discover() { return -1; }
void git_repository_free() {}
int git_repository_head() { return -1; }
int git_repository_init_ext() { return -1; }
int git_repository_init_init_options() { return -1; }
int git_repository_is_shallow() { return -1; }
int git_repository_odb() { return -1; }
int git_repository_open() { return -1; }
void *git_repository_path() { return NULL; }
void *git_repository_workdir() { return NULL; }
int git_reset() { return -1; }
int git_revparse_single() { return -1; }
void *git_status_byindex() { return NULL; }
int git_status_init_options() { return -1; }
int git_status_list_entrycount() { return -1; }
void git_status_list_free() {}
int git_status_list_new() { return -1; }
int git_submodule_foreach() { return -1; }
void git_submodule_free() {}
void *git_submodule_head_id() { return NULL; }
int git_submodule_init() { return -1; }
int git_submodule_lookup() { return -1; }
void *git_submodule_name() { return NULL; }
int git_submodule_open() { return -1; }
void *git_submodule_path() { return NULL; }
int git_submodule_update_strategy() { return -1; }
void *git_submodule_url() { return NULL; }
void *git_tag_target_id() { return NULL; }
int git_transport_register() { return -1; }
int git_transport_smart() { return -1; }
int git_tree_entry_bypath() { return -1; }
void git_tree_entry_free() {}
void *git_tree_entry_id() { return NULL; }
int git_tree_entry_to_object() { return -1; }
int git_tree_free() { return -1; }
void libssh2_exit(void) {}
int libssh2_init(int flags) { (void)flags; return 0; }
