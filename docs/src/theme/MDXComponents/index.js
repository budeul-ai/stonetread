import React from 'react';
import MDXComponents from '@theme-original/MDXComponents';
import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import HandbookExample from '../../HandbookExample';

function MarkdownLink({href, ...props}) {
  // Bundled downloads are files. Keep Docusaurus from appending a route slash.
  const file = href?.startsWith('/') && href.includes('/assets/files/');
  return <MDXComponents.a {...props} href={file ? `pathname://${href}` : href} />;
}

export default { ...MDXComponents, a: MarkdownLink, Tabs, TabItem, HandbookExample };
