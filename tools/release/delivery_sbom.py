"""SPDX for an exact signed delivery file; its external build inventory has a wider scope."""
import hashlib
import uuid

from release_policy import checked, digest, load, must


def delivery_document(artifact, version, channel, audit, inventory_file):
    inventory = load(inventory_file, limit=16 * 1024 * 1024)
    must(inventory['spdxVersion'] == 'SPDX-2.3' and inventory['documentDescribes'] == ['SPDXRef-Release'], 'unrecognized resolved inventory')
    sha = digest(artifact)
    must(audit['status'] == 'pass' and audit['sha256'] == sha, 'unmeasured delivery bytes')
    namespace = str(uuid.uuid5(uuid.NAMESPACE_URL, sha + digest(inventory_file)))
    root = 'SPDXRef-Delivery'
    packages = [{'name':artifact.name, 'SPDXID':root, 'versionInfo':version, 'downloadLocation':'NOASSERTION',
                 'filesAnalyzed':False,'licenseDeclared':'NOASSERTION','licenseConcluded':'NOASSERTION',
                 'copyrightText':'NOASSERTION','checksums':[{'algorithm':'SHA256','checksumValue':sha}]}]
    links = [{'spdxElementId':root,'relationshipType':'OTHER','relatedSpdxElement':'DocumentRef-Build:SPDXRef-Release',
              'comment':'Associated build dependency and license graph; not every build input is embedded in this distribution.'}]
    if channel == 'offline':
        must({'baseline', 'app', 'loader', 'runtime', 'notices', 'checksum_manifest'} <= audit['components'].keys(),
             'offline delivery lacks audited Baseline payloads')
    files = []
    for key, member in sorted(audit['components'].items()):
        # Include the Baseline's measured payloads as constituents of the inner EXE,
        # not as loose files in the ZIP. The full runtime is absent from standard.
        parent = root
        if channel == 'offline' and '!/' in member['path']:
            parent = 'SPDXRef-File-' + hashlib.sha256(b'baseline').hexdigest()[:20]
        sid = 'SPDXRef-File-' + hashlib.sha256(key.encode()).hexdigest()[:20]
        files.append({'SPDXID':sid, 'fileName':'./' + member['path'], 'checksums':[{'algorithm':'SHA256','checksumValue':checked(member['sha256'])}],
                      'licenseConcluded':'NOASSERTION','copyrightText':'NOASSERTION','comment':'Package-audited component: ' + key})
        links.append({'spdxElementId':parent, 'relationshipType':'CONTAINS','relatedSpdxElement':sid})
    must(files, 'no measured components in delivery SBOM')
    return {'spdxVersion':'SPDX-2.3','SPDXID':'SPDXRef-DOCUMENT','dataLicense':'CC0-1.0',
            'name':artifact.name + ' delivery components','documentNamespace':'urn:uuid:'+namespace,
            'creationInfo':{'created':inventory['creationInfo']['created'],'creators':['Tool: nf-delivery-sbom-1']},
            'externalDocumentRefs':[{'externalDocumentId':'DocumentRef-Build','spdxDocument':inventory['documentNamespace'],
                                     'checksum':{'algorithm':'SHA256','checksumValue':digest(inventory_file)}}],
            'comment':'Exact delivery subject and selected audited members. Full resolved license texts are in THIRD-PARTY-NOTICES.txt and the referenced build inventory.',
            'documentDescribes':[root],'packages':packages,'files':files,'relationships':links}
