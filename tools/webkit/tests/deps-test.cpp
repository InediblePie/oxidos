// `cargo xtask webkit-deps-test`: each library of phase 2 does one real piece of work on rust_os.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include <cairo-ft.h>
#include <cairo.h>
#include <curl/curl.h>
#include <fontconfig/fcfreetype.h>
#include <libpsl.h>
#include <openssl/evp.h>
#include <openssl/rand.h>
#include <openssl/ssl.h>

#include <ft2build.h>
#include FT_FREETYPE_H
#include <hb-ft.h>
#include <hb-icu.h>
#include <hb.h>
#include <jpeglib.h>
#include <libxml/HTMLparser.h>
#include <libxml/parser.h>
#include <png.h>
#include <sqlite3.h>
#include <webp/decode.h>
#include <webp/encode.h>
#include <zlib.h>

static void check(const char* name, bool ok)
{
    printf("%s %s\n", ok ? "ok" : "FAILED", name);
    if (!ok)
        exit(1);
}

int main(int argc, char** argv)
{
    // zlib
    unsigned char in[4000], packed[4200], out[4000];
    for (int i = 0; i < 4000; i++)
        in[i] = "rust_os "[i % 8];
    uLongf n = sizeof packed, m = sizeof out;
    check("zlib", compress(packed, &n, in, sizeof in) == Z_OK && n < 200 && uncompress(out, &m, packed, n) == Z_OK && m == 4000 && !memcmp(in, out, m));

    // libpng: write an image to memory and read it back.
    unsigned char pixels[16 * 16 * 4];
    for (int i = 0; i < 16 * 16 * 4; i++)
        pixels[i] = (unsigned char)(i * 7);
    png_image image = {};
    image.version = PNG_IMAGE_VERSION;
    image.width = image.height = 16;
    image.format = PNG_FORMAT_RGBA;
    png_alloc_size_t size = 0;
    png_image_write_to_memory(&image, nullptr, &size, 0, pixels, 0, nullptr);
    std::vector<unsigned char> png(size);
    bool wrote = png_image_write_to_memory(&image, png.data(), &size, 0, pixels, 0, nullptr);
    png_image back = {};
    back.version = PNG_IMAGE_VERSION;
    unsigned char decoded[16 * 16 * 4];
    check("png", wrote && png_image_begin_read_from_memory(&back, png.data(), size) && (back.format = PNG_FORMAT_RGBA, png_image_finish_read(&back, nullptr, decoded, 0, nullptr)) && !memcmp(pixels, decoded, sizeof pixels));

    // libjpeg-turbo: compress a flat grey image and decompress it.
    jpeg_compress_struct c;
    jpeg_error_mgr err;
    c.err = jpeg_std_error(&err);
    jpeg_create_compress(&c);
    unsigned char* jpg = nullptr;
    unsigned long jpgSize = 0;
    jpeg_mem_dest(&c, &jpg, &jpgSize);
    c.image_width = c.image_height = 16;
    c.input_components = 3;
    c.in_color_space = JCS_RGB;
    jpeg_set_defaults(&c);
    jpeg_start_compress(&c, TRUE);
    unsigned char row[16 * 3];
    memset(row, 100, sizeof row);
    JSAMPROW rows[1] = { row };
    while (c.next_scanline < c.image_height)
        jpeg_write_scanlines(&c, rows, 1);
    jpeg_finish_compress(&c);
    jpeg_destroy_compress(&c);
    jpeg_decompress_struct d;
    d.err = jpeg_std_error(&err);
    jpeg_create_decompress(&d);
    jpeg_mem_src(&d, jpg, jpgSize);
    jpeg_read_header(&d, TRUE);
    jpeg_start_decompress(&d);
    while (d.output_scanline < d.output_height)
        jpeg_read_scanlines(&d, rows, 1);
    jpeg_finish_decompress(&d);
    jpeg_destroy_decompress(&d);
    check("jpeg", row[0] > 90 && row[0] < 110);

    // libwebp
    uint8_t* webp = nullptr;
    size_t webpSize = WebPEncodeLosslessRGBA(pixels, 16, 16, 64, &webp);
    int w = 0, h = 0;
    uint8_t* rgba = webpSize ? WebPDecodeRGBA(webp, webpSize, &w, &h) : nullptr;
    check("webp", rgba && w == 16 && h == 16 && !memcmp(rgba, pixels, 4));

    // FreeType + HarfBuzz: shape and rasterise a word with a real font.
    FT_Library ft;
    FT_Face face;
    check("font", argc > 1 && !FT_Init_FreeType(&ft) && !FT_New_Face(ft, argv[1], 0, &face) && !FT_Set_Pixel_Sizes(face, 0, 32));
    hb_font_t* font = hb_ft_font_create_referenced(face);
    hb_buffer_t* buffer = hb_buffer_create();
    hb_buffer_set_unicode_funcs(buffer, hb_icu_get_unicode_funcs());
    hb_buffer_add_utf8(buffer, "office", -1, 0, -1);
    hb_buffer_guess_segment_properties(buffer);
    hb_shape(font, buffer, nullptr, 0);
    unsigned glyphs = 0;
    hb_glyph_info_t* info = hb_buffer_get_glyph_infos(buffer, &glyphs);
    long ink = 0;
    for (unsigned i = 0; i < glyphs; i++) {
        if (FT_Load_Glyph(face, info[i].codepoint, FT_LOAD_RENDER))
            continue;
        const FT_Bitmap& bm = face->glyph->bitmap;
        for (unsigned y = 0; y < bm.rows; y++)
            for (unsigned x = 0; x < bm.width; x++)
                ink += bm.buffer[y * bm.pitch + x] > 128;
    }
    // Fewer glyphs than the six letters: the font's ligatures were applied.
    check("shaping", glyphs >= 3 && glyphs < 6 && ink > 100);

    // libxml2: forgiving HTML parsing and strict XML.
    const char* html = "<title>t</title><p>caf&eacute; <b>bold";
    htmlDocPtr doc = htmlReadMemory(html, (int)strlen(html), "x.html", "utf-8", HTML_PARSE_NOERROR | HTML_PARSE_NOWARNING);
    xmlChar* text = doc ? xmlNodeGetContent(xmlDocGetRootElement(doc)) : nullptr;
    check("html", text && strstr((const char*)text, "caf\xc3\xa9 bold"));
    xmlDocPtr bad = xmlReadMemory("<a><b></a>", 10, "x.xml", nullptr, XML_PARSE_NOERROR | XML_PARSE_NOWARNING);
    check("xml", !bad);

    // SQLite on the disk filesystem (cookies and storage need it).
    sqlite3* db;
    remove("/root/deps-test.db");
    bool sql = sqlite3_open("/root/deps-test.db", &db) == SQLITE_OK
        && sqlite3_exec(db, "create table t(a); insert into t values (1),(2),(39);", nullptr, nullptr, nullptr) == SQLITE_OK;
    sqlite3_close(db);
    sqlite3_stmt* stmt = nullptr;
    sql = sql && sqlite3_open("/root/deps-test.db", &db) == SQLITE_OK && sqlite3_prepare_v2(db, "select sum(a) from t", -1, &stmt, nullptr) == SQLITE_OK
        && sqlite3_step(stmt) == SQLITE_ROW && sqlite3_column_int(stmt, 0) == 42;
    if (!sql)
        printf("sqlite: %s\n", sqlite3_errmsg(db));
    check("sqlite", sql);
    // Fontconfig finds the system's fonts by generic name.
    FcPattern* want = FcNameParse((const FcChar8*)"monospace");
    FcConfigSubstitute(nullptr, want, FcMatchPattern);
    FcDefaultSubstitute(want);
    FcResult result;
    FcPattern* match = FcFontMatch(nullptr, want, &result);
    FcChar8* file = nullptr;
    check("fontconfig", match && FcPatternGetString(match, FC_FILE, 0, &file) == FcResultMatch && strstr((const char*)file, "DejaVuSansMono"));

    // Cairo (with pixman): text in that font, and a gradient, onto an image.
    cairo_surface_t* surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 200, 60);
    cairo_t* cr = cairo_create(surface);
    cairo_set_source_rgb(cr, 1, 1, 1);
    cairo_paint(cr);
    cairo_font_face_t* cairoFace = cairo_ft_font_face_create_for_pattern(match);
    cairo_set_font_face(cr, cairoFace);
    cairo_set_font_size(cr, 32);
    cairo_set_source_rgb(cr, 0, 0, 0);
    cairo_move_to(cr, 8, 40);
    cairo_show_text(cr, "rust_os");
    cairo_pattern_t* gradient = cairo_pattern_create_linear(0, 50, 200, 50);
    cairo_pattern_add_color_stop_rgb(gradient, 0, 1, 0, 0);
    cairo_pattern_add_color_stop_rgb(gradient, 1, 0, 0, 1);
    cairo_set_source(cr, gradient);
    cairo_rectangle(cr, 0, 50, 200, 10);
    cairo_fill(cr);
    cairo_surface_flush(surface);
    const uint32_t* px = (const uint32_t*)cairo_image_surface_get_data(surface);
    int stride = cairo_image_surface_get_stride(surface) / 4;
    int dark = 0;
    for (int y = 0; y < 50; y++)
        for (int x = 0; x < 200; x++)
            dark += (px[y * stride + x] & 0xff) < 80;
    uint32_t left = px[55 * stride + 2], right = px[55 * stride + 197];
    check("cairo", cairo_status(cr) == CAIRO_STATUS_SUCCESS && dark > 200 && ((left >> 16) & 0xff) > 200 && (right & 0xff) > 200);

    // OpenSSL: a digest, random bytes and the root certificates.
    unsigned char digest[32], random[32] = {};
    unsigned digestLength = 0;
    check("digest", EVP_Digest("abc", 3, digest, &digestLength, EVP_sha256(), nullptr) && digestLength == 32 && digest[0] == 0xba && digest[31] == 0xad);
    check("random", RAND_bytes(random, sizeof random) == 1);
    SSL_CTX* tls = SSL_CTX_new(TLS_client_method());
    check("certificates", tls && SSL_CTX_load_verify_locations(tls, "/etc/ssl/certs/ca-certificates.crt", nullptr) == 1);

    // libcurl as configured, and the public suffix list (cookie domains).
    const curl_version_info_data* info_ = curl_version_info(CURLVERSION_NOW);
    printf("curl %s, %s\n", info_->version, info_->ssl_version);
    check("curl", (info_->features & CURL_VERSION_SSL) && (info_->features & CURL_VERSION_HTTP2) && (info_->features & CURL_VERSION_BROTLI) && (info_->features & CURL_VERSION_LIBZ));
    check("psl", psl_is_public_suffix(psl_builtin(), "co.uk") && !psl_is_public_suffix(psl_builtin(), "example.co.uk"));

    // By hand (it needs the Internet): `deps-test FONT URL` fetches the URL.
    if (argc > 2) {
        CURL* curl = curl_easy_init();
        std::string body;
        curl_easy_setopt(curl, CURLOPT_URL, argv[2]);
        curl_easy_setopt(curl, CURLOPT_FOLLOWLOCATION, 1L);
        curl_easy_setopt(curl, CURLOPT_ACCEPT_ENCODING, "");
        curl_easy_setopt(curl, CURLOPT_WRITEDATA, &body);
        curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, +[](char* data, size_t size, size_t count, void* out) -> size_t {
            static_cast<std::string*>(out)->append(data, size * count);
            return size * count;
        });
        CURLcode code = curl_easy_perform(curl);
        long status = 0, version = 0;
        curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &status);
        curl_easy_getinfo(curl, CURLINFO_HTTP_VERSION, &version);
        printf("fetch: %s, status %ld, HTTP %s, %zu bytes\n", curl_easy_strerror(code), status, version == CURL_HTTP_VERSION_2_0 ? "2" : "1", body.size());
        curl_easy_cleanup(curl);
    }
    printf("deps-test done\n");
    return 0;
}
