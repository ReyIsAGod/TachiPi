'use strict';
/* Fixture LNReader plugin for ln-host tests: exercises cheerio, storage,
 * dayjs, errors, and the allowlist (fs must be blocked). */
const cheerio = require('cheerio');
const dayjs = require('dayjs');
const { storage } = require('@libs/storage');

class TestPlugin {
  constructor() {
    this.id = 'testplugin';
    this.name = 'Test Plugin';
    this.site = 'https://example.com/';
    this.lang = 'en';
    this.version = '1.0.0';
    this.icon = '';
  }
  async popularNovels(page) {
    return [{ name: 'Fixture Novel', path: '/novel/fixture', cover: '/cover.jpg' }];
  }
  async searchNovels(term) {
    storage.set('lastQuery', term);
    return [{ name: 'Fixture Novel', path: '/novel/fixture', cover: '/cover.jpg' }];
  }
  async parseNovel(path) {
    const $ = cheerio.load('<div id="chapters"><a href="/novel/fixture/ch1">Chapter 1</a><a href="/novel/fixture/ch2">Chapter 2</a></div>');
    const chapters = [];
    $('#chapters a').each((i, el) => {
      chapters.push({ name: $(el).text(), path: $(el).attr('href'), chapterNumber: i + 1, releaseTime: dayjs().toISOString() });
    });
    return { name: 'Fixture Novel', path, cover: '/cover.jpg', summary: 'A fixture.', genres: 'Action, Fantasy', status: 'Ongoing', chapters };
  }
  async parseChapter(path) {
    return '<p onclick="evil()">Hello <script>alert(1)</script>world</p>';
  }
  async tryFs() {
    require('fs');
    return 'leaked';
  }
}
module.exports = { default: new TestPlugin() };
